use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, Request, StatusCode, header};
use http_body::Body;
use http_body_util::BodyExt;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use rustnx_hosting::{
    CancellationToken, Configuration, Host, HostApplicationBuilder, HostApplicationBuilderSettings,
    HostApplicationLifetime, HostEnvironment, ServiceCollection, ServiceInstaller, ServiceProvider,
    shutdown_signal,
};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinSet;

use crate::antiforgery::{
    Antiforgery, AntiforgeryOptions, AntiforgeryServiceCollectionExt, antiforgery_middleware,
};
use crate::context::{RequestContext, futures_catch_unwind, panic_payload_message};
use crate::cors::{CorsOptions, cors_middleware};
use crate::endpoint::Endpoint;
use crate::error::{WebError, WebResult};
use crate::extract::EndpointHandler;
use crate::filter::EndpointFilterRegistration;
use crate::forwarded::{ForwardedHeadersOptions, forwarded_headers_middleware};
use crate::group::RouteGroup;
use crate::logging::{HttpLoggingOptions, http_logging_middleware};
use crate::metadata::{BodySizeLimitMetadata, RouteHandlerBuilder, RouteMetadata};
use crate::middleware::{
    Middleware, MiddlewareService, Next, boxed_middleware, service_middleware,
};
use crate::problem::{
    ClosureExceptionHandler, ExceptionHandler, ExceptionHandlerOptions, ExceptionHandlerPipeline,
    ExceptionHandlerRegistration, ProblemDetailsOptions,
};
use crate::rate_limit::{RateLimiterOptions, rate_limiter_middleware};
use crate::response::{Results, WebBody, WebResponse};
use crate::router::{EndpointInfo, EndpointInvoker, Handler, RouteId, RouteMatch, Router};
use crate::{assets, static_files};

pub const DEFAULT_MAX_BODY_SIZE_BYTES: usize = 1024 * 1024;
pub const DEFAULT_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_MAX_CONNECTIONS: usize = 10_000;

/// Delay before retrying `accept()` after a resource error such as `EMFILE`.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HttpServerOptions {
    pub max_body_size_bytes: usize,
    pub request_timeout: Option<Duration>,
    pub shutdown_drain_timeout: Option<Duration>,
    /// Maximum time a client may take to send the complete request head (request line and
    /// headers). Connections that exceed it are closed. Protects against slowloris attacks.
    /// `None` disables the limit.
    pub header_read_timeout: Option<Duration>,
    /// Maximum time a client may take to send the complete request body. Exceeding it returns
    /// `408 Request Timeout` and closes the connection. `None` disables the limit.
    pub body_read_timeout: Option<Duration>,
    /// Maximum number of concurrently open connections. When reached, the server stops
    /// accepting until a connection closes. `None` disables the limit.
    pub max_connections: Option<usize>,
    /// Serve connections on this many dedicated threads, each running its own
    /// single-threaded runtime with its own `SO_REUSEPORT` listener. The kernel spreads
    /// connections across the listeners and a connection never moves between threads.
    ///
    /// `None` (the default) serves on the caller's runtime. Experimental, Unix only.
    /// Other processes of the same user can bind the same port while it is in use.
    pub per_core_workers: Option<usize>,
}

impl Default for HttpServerOptions {
    fn default() -> Self {
        Self {
            max_body_size_bytes: DEFAULT_MAX_BODY_SIZE_BYTES,
            request_timeout: None,
            shutdown_drain_timeout: Some(Duration::from_secs(10)),
            header_read_timeout: Some(DEFAULT_HEADER_READ_TIMEOUT),
            body_read_timeout: Some(DEFAULT_BODY_READ_TIMEOUT),
            max_connections: Some(DEFAULT_MAX_CONNECTIONS),
            per_core_workers: None,
        }
    }
}

pub struct WebApplicationBuilder {
    host_builder: HostApplicationBuilder,
    server_options: HttpServerOptions,
    antiforgery_options: Option<AntiforgeryOptions>,
    cors_options: CorsOptions,
    forwarded_options: ForwardedHeadersOptions,
    rate_limiter_options: RateLimiterOptions,
    problem_options: ProblemDetailsOptions,
    exception_options: ExceptionHandlerOptions,
    exception_handlers: Vec<ExceptionHandlerRegistration>,
}

impl Default for WebApplicationBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl WebApplicationBuilder {
    pub fn new() -> Self {
        Self::with_host_builder(HostApplicationBuilder::new())
    }

    pub fn with_args<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::with_host_builder(HostApplicationBuilder::with_args(args))
    }

    /// Creates a builder, configuring the host settings on top of the defaults.
    pub fn with_settings(configure: impl FnOnce(&mut HostApplicationBuilderSettings)) -> Self {
        Self::with_host_builder(HostApplicationBuilder::with_settings(configure))
    }

    fn with_host_builder(host_builder: HostApplicationBuilder) -> Self {
        let include_details = host_builder.environment.is_development();
        Self {
            host_builder,
            server_options: HttpServerOptions::default(),
            antiforgery_options: None,
            cors_options: CorsOptions::new(),
            forwarded_options: ForwardedHeadersOptions::default(),
            rate_limiter_options: RateLimiterOptions::new(),
            problem_options: ProblemDetailsOptions::default(),
            exception_options: ExceptionHandlerOptions { include_details },
            exception_handlers: Vec::new(),
        }
    }

    pub fn services(&mut self) -> &mut ServiceCollection {
        &mut self.host_builder.services
    }

    /// Runs a [`ServiceInstaller`] (or batch of installers) with this builder's [`Configuration`].
    pub fn install(&mut self, installer: impl ServiceInstaller) -> &mut Self {
        self.host_builder.install(installer);
        self
    }

    /// Runs a [`ServiceInstaller`] (or batch of installers) with an explicit [`Configuration`].
    pub fn install_with_config(
        &mut self,
        installer: impl ServiceInstaller,
        configuration: &Configuration,
    ) -> &mut Self {
        self.host_builder
            .install_with_config(installer, configuration);
        self
    }

    pub fn configuration(&self) -> &Configuration {
        &self.host_builder.configuration
    }

    pub fn environment(&self) -> &HostEnvironment {
        &self.host_builder.environment
    }

    pub fn host(&mut self) -> &mut HostApplicationBuilder {
        &mut self.host_builder
    }

    pub fn configure_server<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut HttpServerOptions),
    {
        configure(&mut self.server_options);
        self
    }

    pub fn add_cors<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut CorsOptions),
    {
        configure(&mut self.cors_options);
        self
    }

    pub fn add_antiforgery<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut AntiforgeryOptions),
    {
        let options = self
            .antiforgery_options
            .get_or_insert_with(AntiforgeryOptions::default);
        configure(options);
        self
    }

    pub fn configure_forwarded_headers<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut ForwardedHeadersOptions),
    {
        configure(&mut self.forwarded_options);
        self
    }

    pub fn add_rate_limiter<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut RateLimiterOptions),
    {
        configure(&mut self.rate_limiter_options);
        self
    }

    pub fn add_problem_details<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut ProblemDetailsOptions),
    {
        configure(&mut self.problem_options);
        self
    }

    pub fn configure_exception_handler<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut ExceptionHandlerOptions),
    {
        configure(&mut self.exception_options);
        self
    }

    pub fn add_exception_handler<H>(&mut self) -> &mut Self
    where
        H: ExceptionHandler + 'static,
    {
        self.exception_handlers
            .push(ExceptionHandlerRegistration::Resolver(Arc::new(
                |context| {
                    let handler = context.services().get::<H>()?;
                    Ok(handler as Arc<dyn ExceptionHandler>)
                },
            )));
        self
    }

    pub fn add_exception_handler_instance<H>(&mut self, handler: H) -> &mut Self
    where
        H: ExceptionHandler,
    {
        self.exception_handlers
            .push(ExceptionHandlerRegistration::Instance(Arc::new(handler)));
        self
    }

    pub fn add_exception_handler_fn<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(RequestContext, Arc<WebError>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<Option<WebResponse>>> + Send + 'static,
    {
        self.add_exception_handler_instance(ClosureExceptionHandler::new(handler))
    }

    pub fn build(self) -> WebApplication {
        self.try_build()
            .expect("failed to build WebApplication host")
    }

    pub fn try_build(mut self) -> WebResult<WebApplication> {
        self.cors_options
            .validate()
            .map_err(|error| WebError::Internal(error.to_string()))?;
        if let Some(antiforgery_options) = self.antiforgery_options.take() {
            self.host_builder
                .services
                .add_antiforgery(|o| *o = antiforgery_options)?;
        }
        let host = self.host_builder.build()?;
        let services = host.services().clone();
        let configuration = host.configuration().clone();
        let environment = host.environment().clone();
        let lifetime = host.lifetime().clone();

        Ok(WebApplication {
            host: Arc::new(AsyncMutex::new(host)),
            services,
            configuration,
            environment,
            lifetime,
            router: Router::new(),
            middleware: Arc::from(Vec::new()),
            middleware_markers: HashSet::new(),
            startup_checks: HashMap::new(),
            server_options: self.server_options,
            cors_options: self.cors_options,
            forwarded_options: self.forwarded_options,
            rate_limiter_options: self.rate_limiter_options,
            problem_options: self.problem_options,
            exception_pipeline: ExceptionHandlerPipeline::new(
                self.exception_handlers,
                self.exception_options,
            ),
        })
    }
}

type StartupCheck = Arc<dyn Fn(&WebApplication) -> WebResult<()> + Send + Sync>;

#[derive(Clone)]
pub struct WebApplication {
    host: Arc<AsyncMutex<Host>>,
    services: ServiceProvider,
    configuration: Configuration,
    environment: HostEnvironment,
    lifetime: HostApplicationLifetime,
    router: Router,
    /// Shared so each request's pipeline borrows it instead of being rebuilt.
    middleware: Arc<[Middleware]>,
    middleware_markers: HashSet<TypeId>,
    startup_checks: HashMap<TypeId, StartupCheck>,
    server_options: HttpServerOptions,
    cors_options: CorsOptions,
    forwarded_options: ForwardedHeadersOptions,
    rate_limiter_options: RateLimiterOptions,
    problem_options: ProblemDetailsOptions,
    exception_pipeline: ExceptionHandlerPipeline,
}

#[derive(Clone)]
enum RouteResolution {
    Found(Handler),
    MethodNotAllowed(Vec<&'static str>),
    Options(Vec<&'static str>),
    BadRequest(String),
    NotFound,
}

impl WebApplication {
    pub fn builder() -> WebApplicationBuilder {
        WebApplicationBuilder::new()
    }

    pub fn builder_with_args<I, S>(args: I) -> WebApplicationBuilder
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        WebApplicationBuilder::with_args(args)
    }

    /// Creates a builder, configuring the host settings on top of the defaults:
    ///
    /// ```no_run
    /// # use rustnx_web::WebApplication;
    /// let builder = WebApplication::builder_with_settings(|settings| {
    ///     settings.environment_name = Some("Development".to_string());
    /// });
    /// ```
    pub fn builder_with_settings(
        configure: impl FnOnce(&mut HostApplicationBuilderSettings),
    ) -> WebApplicationBuilder {
        WebApplicationBuilder::with_settings(configure)
    }

    pub fn services(&self) -> &ServiceProvider {
        &self.services
    }

    pub fn configuration(&self) -> &Configuration {
        &self.configuration
    }

    pub fn environment(&self) -> &HostEnvironment {
        &self.environment
    }

    pub fn lifetime(&self) -> &HostApplicationLifetime {
        &self.lifetime
    }

    pub fn mark_middleware<M: 'static>(&mut self) -> &mut Self {
        self.middleware_markers.insert(TypeId::of::<M>());
        self
    }

    pub fn has_middleware<M: 'static>(&self) -> bool {
        self.middleware_markers.contains(&TypeId::of::<M>())
    }

    pub fn register_startup_check<K: 'static, F>(&mut self, check: F) -> &mut Self
    where
        F: Fn(&WebApplication) -> WebResult<()> + Send + Sync + 'static,
    {
        self.startup_checks
            .entry(TypeId::of::<K>())
            .or_insert_with(|| Arc::new(check));
        self
    }

    pub fn validate(&self) -> WebResult<()> {
        for check in self.startup_checks.values() {
            check(self)?;
        }
        Ok(())
    }

    pub async fn start_host(&self) -> WebResult<()> {
        self.validate()?;
        let mut host = self.host.lock().await;
        host.start().await?;
        Ok(())
    }

    pub async fn stop_host(&self) -> WebResult<()> {
        let mut host = self.host.lock().await;
        host.stop().await?;
        Ok(())
    }

    pub fn server_options(&self) -> &HttpServerOptions {
        &self.server_options
    }

    pub fn configure_server<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut HttpServerOptions),
    {
        configure(&mut self.server_options);
        self
    }

    pub fn add_problem_details<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut ProblemDetailsOptions),
    {
        configure(&mut self.problem_options);
        self
    }

    pub fn metadata(&self, method: &Method, path: &str) -> Option<&RouteMetadata> {
        self.router.metadata(method, path)
    }

    pub fn endpoints(&self) -> Vec<EndpointInfo<'_>> {
        self.router.endpoints()
    }

    fn push_middleware(&mut self, middleware: Middleware) {
        let mut chain = self.middleware.to_vec();
        chain.push(middleware);
        self.middleware = chain.into();
    }

    pub fn use_middleware<F, Fut>(&mut self, middleware: F) -> &mut Self
    where
        F: Fn(RequestContext, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.push_middleware(boxed_middleware(middleware));
        self
    }

    pub fn use_service_middleware<M>(&mut self) -> &mut Self
    where
        M: MiddlewareService,
    {
        self.push_middleware(service_middleware::<M>());
        self
    }

    pub fn use_cors(&mut self) -> &mut Self {
        let options = self.cors_options.clone();
        self.push_middleware(cors_middleware(None, options));
        self
    }

    pub fn use_cors_policy(&mut self, policy_name: impl Into<String>) -> &mut Self {
        let options = self.cors_options.clone();
        self.push_middleware(cors_middleware(Some(policy_name.into()), options));
        self
    }

    pub fn use_forwarded_headers(&mut self) -> &mut Self {
        let options = self.forwarded_options.clone();
        self.push_middleware(forwarded_headers_middleware(options));
        self
    }

    pub fn use_http_logging(&mut self) -> &mut Self {
        self.use_http_logging_with(|_| {})
    }

    /// Adds request logging, configuring [`HttpLoggingOptions`] on top of the defaults.
    pub fn use_http_logging_with(
        &mut self,
        configure: impl FnOnce(&mut HttpLoggingOptions),
    ) -> &mut Self {
        let mut options = HttpLoggingOptions::default();
        configure(&mut options);
        self.push_middleware(http_logging_middleware(options));
        self
    }

    pub fn use_rate_limiter(&mut self) -> &mut Self {
        let options = self.rate_limiter_options.clone();
        self.push_middleware(rate_limiter_middleware(options));
        self
    }

    pub fn use_antiforgery(&mut self) -> &mut Self {
        self.mark_middleware::<Antiforgery>();
        self.push_middleware(antiforgery_middleware());
        self
    }

    pub fn is_antiforgery_enabled(&self) -> bool {
        self.has_middleware::<Antiforgery>()
    }

    pub fn group(&mut self, prefix: &str) -> RouteGroup<'_> {
        RouteGroup::new(self, prefix)
    }

    /// Serves files from `root` under `request_path`.
    ///
    /// Directory requests resolve to `index.html`. The root is canonicalized at
    /// registration time and requests that escape it are rejected.
    pub fn map_static(
        &mut self,
        request_path: &str,
        root: impl AsRef<Path>,
    ) -> WebResult<RouteHandlerBuilder<'_>> {
        let root = static_files::canonical_root(root)?;
        let (exact, wildcard) = static_files::route_patterns(request_path);

        let mut extra_ids = Vec::with_capacity(exact.len());
        for path in &exact {
            let id = self
                .map_get(path, static_files::handler(Arc::clone(&root), false))?
                .id()
                .clone();
            extra_ids.push(id);
        }

        let wildcard_id = self
            .map_get(&wildcard, static_files::handler(root, true))?
            .id()
            .clone();

        Ok(RouteHandlerBuilder::new(self, wildcard_id).with_extra_ids(extra_ids))
    }

    /// Serves in-memory or embedded assets from `provider` under `request_path`.
    ///
    /// Directory-like requests resolve to `index.html`. Providers use relative
    /// `/`-separated keys with no leading slash.
    pub fn map_assets(
        &mut self,
        request_path: &str,
        provider: impl assets::AssetProvider,
    ) -> WebResult<RouteHandlerBuilder<'_>> {
        let provider: Arc<dyn assets::AssetProvider> = Arc::new(provider);
        let (exact, wildcard) = static_files::route_patterns(request_path);

        let mut extra_ids = Vec::with_capacity(exact.len());
        for path in &exact {
            let id = self
                .map_get(path, assets::handler(Arc::clone(&provider), false))?
                .id()
                .clone();
            extra_ids.push(id);
        }

        let wildcard_id = self
            .map_get(&wildcard, assets::handler(provider, true))?
            .id()
            .clone();

        Ok(RouteHandlerBuilder::new(self, wildcard_id).with_extra_ids(extra_ids))
    }

    /// Serves `file` from `provider` for requests that do not match another route.
    ///
    /// Register this after explicit routes. The root path is registered only
    /// when no `GET` route already exists there.
    pub fn map_fallback_to_file(
        &mut self,
        file: &str,
        provider: impl assets::AssetProvider,
    ) -> WebResult<RouteHandlerBuilder<'_>> {
        let provider: Arc<dyn assets::AssetProvider> = Arc::new(provider);
        let (path, asset) = assets::resolve_fallback(provider.as_ref(), file)?;
        let root = assets::root_route("");

        let mut extra_ids = Vec::new();
        if self.metadata(&Method::GET, &root).is_none() {
            let root_id = self
                .map_get("/", assets::fallback_handler(asset.clone(), path.clone()))?
                .id()
                .clone();
            extra_ids.push(root_id);
        }

        let wildcard_id = self
            .map_get("/{*path}", assets::fallback_handler(asset, path))?
            .id()
            .clone();

        Ok(RouteHandlerBuilder::new(self, wildcard_id).with_extra_ids(extra_ids))
    }

    pub fn map_endpoint(&mut self, endpoint: impl Endpoint) -> WebResult<()> {
        endpoint.map(self)
    }

    pub fn map_endpoints<I, E>(&mut self, endpoints: I) -> WebResult<()>
    where
        I: IntoIterator<Item = E>,
        E: Endpoint,
    {
        for endpoint in endpoints {
            endpoint.map(self)?;
        }

        Ok(())
    }

    pub fn map_get<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::GET, path, handler)
    }

    pub fn map_head<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::HEAD, path, handler)
    }

    pub fn map_post<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::POST, path, handler)
    }

    pub fn map_put<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::PUT, path, handler)
    }

    pub fn map_patch<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::PATCH, path, handler)
    }

    pub fn map_delete<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::DELETE, path, handler)
    }

    pub fn map_options<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        self.map(Method::OPTIONS, path, handler)
    }

    /// Binds `addr` and serves until `SIGINT`/`SIGTERM` (Ctrl+C elsewhere) or
    /// [`HostApplicationLifetime::stop_application`], then shuts down gracefully.
    pub async fn run(self, addr: impl Into<SocketAddr>) -> WebResult<()> {
        let server = self.bind(addr).await?;
        server.run().await
    }

    pub async fn run_with_shutdown(
        self,
        addr: impl Into<SocketAddr>,
        shutdown: CancellationToken,
    ) -> WebResult<()> {
        let server = self.bind(addr).await?;
        server.run_with_shutdown(shutdown).await
    }

    pub async fn bind(self, addr: impl Into<SocketAddr>) -> WebResult<WebServer> {
        let addr = addr.into();
        let listener = if self.server_options.per_core_workers.is_some() {
            bind_reuse_port(addr)
        } else {
            TcpListener::bind(addr).await
        }
        .map_err(|error| {
            WebError::Io(std::io::Error::new(
                error.kind(),
                format!("failed to bind {addr}: {error}"),
            ))
        })?;
        let local_addr = listener.local_addr()?;
        Ok(WebServer {
            app: Arc::new(self),
            listener,
            local_addr,
        })
    }

    pub async fn handle<B>(&self, request: Request<B>) -> WebResponse
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Debug,
    {
        let shutdown = CancellationToken::new();
        self.handle_with_peer_and_shutdown(request, None, &shutdown)
            .await
    }

    pub async fn handle_with_shutdown<B>(
        &self,
        request: Request<B>,
        parent_shutdown: &CancellationToken,
    ) -> WebResponse
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Debug,
    {
        self.handle_with_peer_and_shutdown(request, None, parent_shutdown)
            .await
    }

    pub async fn handle_with_peer_and_shutdown<B>(
        &self,
        request: Request<B>,
        peer_addr: Option<SocketAddr>,
        parent_shutdown: &CancellationToken,
    ) -> WebResponse
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Debug,
    {
        let parent_shutdown = Arc::new(parent_shutdown.clone());
        self.handle_shared(request, peer_addr, &parent_shutdown)
            .await
    }

    /// Request entry point used by the server. `parent_shutdown` is owned by the connection,
    /// so sharing it with the request touches no state shared between worker threads.
    async fn handle_shared<B>(
        &self,
        request: Request<B>,
        peer_addr: Option<SocketAddr>,
        parent_shutdown: &Arc<CancellationToken>,
    ) -> WebResponse
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Debug,
    {
        let (parts, body) = request.into_parts();
        let is_head = parts.method == Method::HEAD;
        let (request_token, timed_out) = if self.server_options.request_timeout.is_some() {
            (
                Arc::new(parent_shutdown.child_token()),
                Some(Arc::new(AtomicBool::new(false))),
            )
        } else {
            (Arc::clone(parent_shutdown), None)
        };

        let preflight_method = (parts.method == Method::OPTIONS)
            .then(|| {
                parts
                    .headers
                    .get("access-control-request-method")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| Method::from_bytes(raw.trim().as_bytes()).ok())
            })
            .flatten();

        let (route, endpoint_metadata, params, ordered_params) = match self
            .router
            .route_with_preflight(&parts.method, parts.uri.path(), preflight_method.as_ref())
        {
            RouteMatch::Found {
                handler,
                metadata,
                params,
                ordered_params,
            } => (
                RouteResolution::Found(handler),
                Some(metadata),
                params,
                ordered_params,
            ),
            RouteMatch::MethodNotAllowed(allowed) => (
                RouteResolution::MethodNotAllowed(allowed),
                None,
                HashMap::new(),
                Vec::new(),
            ),
            RouteMatch::Options { allowed, metadata } => (
                RouteResolution::Options(allowed),
                metadata,
                HashMap::new(),
                Vec::new(),
            ),
            RouteMatch::BadRequest(message) => (
                RouteResolution::BadRequest(message),
                None,
                HashMap::new(),
                Vec::new(),
            ),
            RouteMatch::NotFound => (RouteResolution::NotFound, None, HashMap::new(), Vec::new()),
        };

        let body_result = if body.is_end_stream() {
            Ok(Bytes::new())
        } else {
            let max_body_size = endpoint_metadata
                .as_deref()
                .and_then(RouteMetadata::get_typed_metadata::<BodySizeLimitMetadata>)
                .map_or(self.server_options.max_body_size_bytes, |limit| {
                    limit.max_bytes
                });
            let body_read = collect_bounded_body(body, &parts.headers, max_body_size);
            match self.server_options.body_read_timeout {
                Some(limit) => tokio::time::timeout(limit, body_read)
                    .await
                    .unwrap_or(Err(WebError::RequestTimeout)),
                None => body_read.await,
            }
        };
        let body_timed_out = matches!(body_result, Err(WebError::RequestTimeout));

        let body_bytes = match &body_result {
            Ok(bytes) => bytes.clone(),
            Err(_) => Bytes::new(),
        };

        let client_ip = peer_addr.map(|addr| addr.ip());

        let (scope, provider) = if self.services.needs_request_scope() {
            let scope = RequestScope::new(self.services.create_scope());
            let provider = scope.provider();
            (Some(scope), provider)
        } else {
            (None, self.services.clone())
        };

        let context = RequestContext::new(
            parts.method,
            parts.uri,
            params,
            ordered_params,
            parts.headers,
            body_bytes,
            provider,
            endpoint_metadata,
            client_ip,
            request_token,
            timed_out.clone(),
            body_result.is_err(),
        );

        let pipeline_result: WebResult<WebResponse> = match body_result {
            Err(body_err) if self.middleware.is_empty() => Err(body_err),
            // A rejected body still goes through the middleware, so CORS, logging, metrics,
            // and trace headers cover the 413 / 408 / 400; the endpoint is never called.
            Err(body_err) => {
                let terminal: Handler = Arc::new(move |_context| {
                    let error = body_err.clone_for_handler();
                    Box::pin(async move { Err(error) })
                });
                let pipeline = Next::chain(Arc::clone(&self.middleware), terminal);
                let execution = futures_catch_unwind(pipeline.call(context.clone()));
                await_execution(
                    execution,
                    self.server_options.request_timeout,
                    timed_out.as_deref(),
                    context.cancellation_token(),
                )
                .await
            }
            Ok(_) => {
                if self.middleware.is_empty() {
                    let execution = futures_catch_unwind(dispatch_route(route, context.clone()));
                    await_execution(
                        execution,
                        self.server_options.request_timeout,
                        timed_out.as_deref(),
                        context.cancellation_token(),
                    )
                    .await
                } else {
                    let terminal: Handler = match route {
                        // Hot path: the route's prebuilt handler, no allocation.
                        RouteResolution::Found(handler) => handler,
                        route => Arc::new(move |context| {
                            Box::pin(dispatch_route(route.clone(), context))
                        }),
                    };
                    let pipeline = Next::chain(Arc::clone(&self.middleware), terminal);
                    let execution = futures_catch_unwind(pipeline.call(context.clone()));
                    await_execution(
                        execution,
                        self.server_options.request_timeout,
                        timed_out.as_deref(),
                        context.cancellation_token(),
                    )
                    .await
                }
            }
        };

        let response = match pipeline_result {
            Ok(response) => response,
            Err(error) => {
                self.exception_pipeline
                    .handle(&context, error, &self.problem_options)
                    .await
            }
        };

        let response = match context.run_on_starting(response).await {
            Ok(response) => response,
            Err(error) => {
                self.exception_pipeline
                    .handle(&context, error, &self.problem_options)
                    .await
            }
        };

        let mut final_response = if is_head {
            without_body(response)
        } else {
            response
        };

        if body_timed_out {
            // The unread remainder of the body would corrupt the next request on this connection.
            final_response.headers_mut().insert(
                header::CONNECTION,
                header::HeaderValue::from_static("close"),
            );
        }

        context.run_on_completed().await;
        if let Some(scope) = scope {
            scope.dispose().await;
        }

        final_response
    }

    fn map<H, Args>(
        &mut self,
        method: Method,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        let mut metadata = RouteMetadata::default();
        H::describe_request(&mut metadata)?;

        let invoker = handler.into_invoker();
        let id = self.register_endpoint(method, path, invoker, Vec::new(), Vec::new(), metadata)?;

        Ok(RouteHandlerBuilder::new(self, id))
    }

    pub(crate) fn register_endpoint(
        &mut self,
        method: Method,
        path: &str,
        invoker: EndpointInvoker,
        middleware: Vec<Middleware>,
        filters: Vec<EndpointFilterRegistration>,
        metadata: RouteMetadata,
    ) -> WebResult<RouteId> {
        let id = self
            .router
            .add_invoker(method, path, invoker, middleware, filters)
            .map_err(|error| WebError::Internal(error.to_string()))?;
        *self.router.metadata_mut(&id) = metadata;
        Ok(id)
    }

    pub(crate) fn metadata_by_id(&self, id: &RouteId) -> &RouteMetadata {
        self.router.metadata_by_id(id)
    }

    pub(crate) fn metadata_mut(&mut self, id: &RouteId) -> &mut RouteMetadata {
        self.router.metadata_mut(id)
    }

    pub(crate) fn add_route_filter(&mut self, id: &RouteId, filter: EndpointFilterRegistration) {
        self.router.add_filter(id, filter);
    }

    pub(crate) fn route_name_in_use(&self, name: &str, except: &RouteId) -> bool {
        self.router.name_in_use(name, Some(except))
    }
}

async fn collect_bounded_body<B>(body: B, headers: &HeaderMap, max_bytes: usize) -> WebResult<Bytes>
where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: std::fmt::Debug,
{
    if let Some(raw_len) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        && let Ok(declared_len) = raw_len.trim().parse::<usize>()
        && declared_len > max_bytes
    {
        return Err(WebError::PayloadTooLarge(format!(
            "Payload Too Large: exceeded maximum size of {max_bytes} bytes"
        )));
    }

    let mut body = std::pin::pin!(body);
    let mut buffer = BytesMut::new();
    while let Some(frame_result) = body.frame().await {
        let frame = frame_result.map_err(|error| {
            WebError::BadRequest(format!("failed to read request body: {error:?}"))
        })?;
        if let Ok(chunk) = frame.into_data() {
            if buffer.len().saturating_add(chunk.len()) > max_bytes {
                return Err(WebError::PayloadTooLarge(format!(
                    "Payload Too Large: exceeded maximum size of {max_bytes} bytes"
                )));
            }
            buffer.extend_from_slice(&chunk);
        }
    }

    Ok(buffer.freeze())
}

/// Owns a request's DI scope and guarantees it is disposed exactly once.
///
/// The normal path awaits [`RequestScope::dispose`] after `on_completed` hooks run. If the
/// request future is dropped early (client disconnect, connection aborted at shutdown), `Drop`
/// spawns the disposal on the current runtime so scoped disposables are still released.
struct RequestScope {
    provider: Option<ServiceProvider>,
}

impl RequestScope {
    fn new(provider: ServiceProvider) -> Self {
        Self {
            provider: Some(provider),
        }
    }

    fn provider(&self) -> ServiceProvider {
        self.provider
            .clone()
            .expect("request scope accessed after disposal")
    }

    async fn dispose(mut self) {
        if let Some(provider) = self.provider.take() {
            dispose_request_scope(provider).await;
        }
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        if let Some(provider) = self.provider.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(dispose_request_scope(provider));
        }
    }
}

async fn dispose_request_scope(provider: ServiceProvider) {
    if let Err(error) = provider.dispose().await {
        tracing::warn!(%error, "failed to dispose request service scope");
    }
}

async fn dispatch_route(route: RouteResolution, context: RequestContext) -> WebResult<WebResponse> {
    match route {
        RouteResolution::Found(handler) => handler(context).await,
        RouteResolution::MethodNotAllowed(allowed) => Err(WebError::MethodNotAllowed(allowed)),
        RouteResolution::Options(allowed) => Ok(options_response(allowed)),
        RouteResolution::BadRequest(message) => Err(WebError::BadRequest(message)),
        RouteResolution::NotFound => Err(WebError::NotFound(format!(
            "no route registered for {} {}",
            context.method(),
            context.path()
        ))),
    }
}

async fn await_execution<F>(
    execution: F,
    request_timeout: Option<Duration>,
    timed_out: Option<&AtomicBool>,
    request_token: &CancellationToken,
) -> WebResult<WebResponse>
where
    F: Future<Output = std::result::Result<WebResult<WebResponse>, Box<dyn std::any::Any + Send>>>,
{
    match request_timeout {
        Some(timeout_duration) => {
            let mut execution = std::pin::pin!(execution);
            tokio::select! {
                biased;
                outcome = &mut execution => match outcome {
                    Ok(result) => result,
                    Err(panic_payload) => {
                        Err(WebError::Panic(panic_payload_message(panic_payload)))
                    }
                },
                () = tokio::time::sleep(timeout_duration) => {
                    if let Some(timed_out) = timed_out {
                        timed_out.store(true, Ordering::SeqCst);
                    }
                    request_token.cancel();
                    Err(WebError::Timeout)
                }
            }
        }
        None => match execution.await {
            Ok(result) => result,
            Err(panic_payload) => Err(WebError::Panic(panic_payload_message(panic_payload))),
        },
    }
}

/// Returns `true` for `accept()` errors that only affect the single pending connection
/// (the peer gave up before we accepted it); the listener itself is still healthy.
fn is_connection_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::Interrupted
    )
}

fn options_response(allowed: Vec<&'static str>) -> WebResponse {
    let mut response = Results::status(StatusCode::NO_CONTENT);
    set_allow_header(&mut response, &allowed);
    response
}

fn set_allow_header(response: &mut WebResponse, allowed: &[&'static str]) {
    if let Ok(value) = header::HeaderValue::from_str(&allowed.join(", ")) {
        response.headers_mut().insert(header::ALLOW, value);
    }
}

fn without_body(mut response: WebResponse) -> WebResponse {
    *response.body_mut() = WebBody::empty();
    response
}

struct ConnectionState {
    app: Arc<WebApplication>,
    shutdown: Arc<CancellationToken>,
    peer_addr: SocketAddr,
}

pub struct WebServer {
    app: Arc<WebApplication>,
    listener: TcpListener,
    local_addr: SocketAddr,
}

impl WebServer {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn listening_port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Serves until `SIGINT`/`SIGTERM` (Ctrl+C elsewhere) or
    /// [`HostApplicationLifetime::stop_application`], then shuts down gracefully.
    pub async fn run(self) -> WebResult<()> {
        let shutdown = CancellationToken::new();
        let signal_token = shutdown.clone();
        // Registers the OS handlers now, before the host starts, so no signal is missed.
        let signal = shutdown_signal();

        let watcher = tokio::spawn(async move {
            signal.await;
            signal_token.cancel();
        });

        let result = self.run_with_shutdown(shutdown).await;
        watcher.abort();
        result
    }

    pub async fn run_with_shutdown(self, shutdown: CancellationToken) -> WebResult<()> {
        self.app.start_host().await?;

        let app = self.app;
        // One limit for the whole server, shared by every worker.
        let connection_limit = app
            .server_options
            .max_connections
            .map(|limit| Arc::new(Semaphore::new(limit.max(1))));

        let serve_result = match app.server_options.per_core_workers {
            Some(workers) => {
                serve_per_core(
                    &app,
                    self.listener,
                    self.local_addr,
                    workers.max(1),
                    &shutdown,
                    connection_limit,
                )
                .await
            }
            None => {
                serve_listener(Arc::clone(&app), self.listener, shutdown, connection_limit).await;
                Ok(())
            }
        };

        let stop_res = app.stop_host().await;
        serve_result?;
        if let Some(fatal) = app.lifetime().take_fatal_error() {
            return Err(WebError::Service(fatal));
        }
        stop_res
    }
}

/// Binds a listener with `SO_REUSEPORT`, so further listeners can share the address.
fn bind_reuse_port(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    #[cfg(unix)]
    socket.set_reuseport(true)?;
    socket.bind(addr)?;
    socket.listen(1024)
}

/// Runs `workers` threads, each with a current-thread runtime and its own listener on
/// `local_addr`. Returns once every worker has drained its connections.
async fn serve_per_core(
    app: &Arc<WebApplication>,
    first_listener: TcpListener,
    local_addr: SocketAddr,
    workers: usize,
    shutdown: &CancellationToken,
    connection_limit: Option<Arc<Semaphore>>,
) -> WebResult<()> {
    if !cfg!(unix) {
        return Err(WebError::Internal(
            "per_core_workers requires SO_REUSEPORT (Unix only)".to_string(),
        ));
    }

    // Stops the other workers if one of them fails to start.
    let workers_shutdown = shutdown.child_token();

    let mut listeners = vec![first_listener.into_std()?];
    for _ in 1..workers {
        listeners.push(bind_reuse_port(local_addr)?.into_std()?);
    }

    let mut finished = Vec::with_capacity(workers);
    for (index, listener) in listeners.into_iter().enumerate() {
        let (done, finished_rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
        let app = Arc::clone(app);
        let worker_shutdown = workers_shutdown.clone();
        let connection_limit = connection_limit.clone();

        std::thread::Builder::new()
            .name(format!("rustnx-http-{index}"))
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .and_then(|runtime| {
                        runtime.block_on(async move {
                            let listener = TcpListener::from_std(listener)?;
                            serve_listener(app, listener, worker_shutdown, connection_limit).await;
                            Ok(())
                        })
                    });
                let _ = done.send(result);
            })?;
        finished.push(finished_rx);
    }

    let mut first_error = None;
    for finished_rx in finished {
        let result = finished_rx
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("server worker thread panicked")));
        if let Err(error) = result {
            tracing::error!(%error, "server worker failed");
            workers_shutdown.cancel();
            first_error.get_or_insert(error);
        }
    }

    match first_error {
        Some(error) => Err(WebError::Io(error)),
        None => Ok(()),
    }
}

/// Accepts and serves connections from `listener` on the current runtime until `shutdown`
/// or the application stops, then drains its connections.
async fn serve_listener(
    app: Arc<WebApplication>,
    listener: TcpListener,
    shutdown: CancellationToken,
    connection_limit: Option<Arc<Semaphore>>,
) {
    let drain_timeout = app.server_options.shutdown_drain_timeout;
    let graceful = GracefulShutdown::new();
    let app_stopping = app.lifetime().application_stopping().clone();
    let server_shutdown = shutdown.child_token();
    let mut connections = JoinSet::new();

    let header_read_timeout = app.server_options.header_read_timeout;

    loop {
        while connections.try_join_next().is_some() {}

        let accept = async {
            let permit = match &connection_limit {
                Some(limit) => Some(
                    Arc::clone(limit)
                        .acquire_owned()
                        .await
                        .expect("connection limit semaphore is never closed"),
                ),
                None => None,
            };
            (listener.accept().await, permit)
        };

        let (accepted, permit) = tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = app_stopping.cancelled() => break,
            result = accept => result,
        };

        let (stream, peer_addr) = match accepted {
            Ok(accepted) => accepted,
            Err(error) if is_connection_error(&error) => continue,
            Err(error) => {
                // Typically EMFILE/ENFILE/ENOBUFS. Keep serving: back off and retry
                // instead of tearing the server down without a graceful shutdown.
                tracing::error!(%error, "failed to accept connection; retrying");
                drop(permit);
                let stop = tokio::select! {
                    _ = shutdown.cancelled() => true,
                    _ = app_stopping.cancelled() => true,
                    () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => false,
                };
                if stop {
                    break;
                }
                continue;
            }
        };

        let io = TokioIo::new(stream);
        // Everything a request needs from its connection, behind one per-connection Arc:
        // per-request clones then never contend with other workers.
        let connection_state = Arc::new(ConnectionState {
            app: Arc::clone(&app),
            shutdown: Arc::new(server_shutdown.child_token()),
            peer_addr,
        });

        let service = service_fn(move |request| {
            let state = Arc::clone(&connection_state);
            async move {
                Ok::<_, std::convert::Infallible>(
                    state
                        .app
                        .handle_shared(request, Some(state.peer_addr), &state.shutdown)
                        .await,
                )
            }
        });

        let mut builder = http1::Builder::new();
        // hyper only enforces `header_read_timeout` when a timer is configured.
        builder
            .timer(TokioTimer::new())
            .header_read_timeout(header_read_timeout);
        let connection = builder.serve_connection(io, service);
        let connection = graceful.watch(connection);

        connections.spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, %peer_addr, "connection closed with error");
            }
            drop(permit);
        });
    }

    drop(listener);
    server_shutdown.cancel();

    let timed_out = match drain_timeout {
        Some(timeout) => tokio::time::timeout(timeout, graceful.shutdown())
            .await
            .is_err(),
        None => {
            graceful.shutdown().await;
            false
        }
    };

    if timed_out {
        tracing::warn!("graceful shutdown drain timeout elapsed; aborting remaining connections");
        connections.abort_all();
    }
    while connections.join_next().await.is_some() {}
}

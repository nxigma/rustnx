use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, Request, StatusCode, header};
use http_body::Body;
use http_body_util::BodyExt;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;
use tsnx_hosting::{
    CancellationToken, Configuration, Host, HostApplicationBuilder, HostApplicationBuilderSettings,
    HostApplicationLifetime, HostEnvironment, ServiceCollection, ServiceProvider,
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
use crate::metadata::{RouteHandlerBuilder, RouteMetadata};
use crate::middleware::{
    Middleware, MiddlewareService, Next, boxed_middleware, compose, service_middleware,
};
use crate::problem::{
    ClosureExceptionHandler, ExceptionHandler, ExceptionHandlerOptions, ExceptionHandlerPipeline,
    ExceptionHandlerRegistration, ProblemDetailsOptions,
};
use crate::rate_limit::{RateLimiterOptions, rate_limiter_middleware};
use crate::response::{Results, WebBody, WebResponse};
use crate::router::{EndpointInfo, EndpointInvoker, Handler, RouteId, RouteMatch, Router};

pub const DEFAULT_MAX_BODY_SIZE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct HttpServerOptions {
    pub max_body_size_bytes: usize,
    pub request_timeout: Option<Duration>,
    pub shutdown_drain_timeout: Option<Duration>,
}

impl Default for HttpServerOptions {
    fn default() -> Self {
        Self {
            max_body_size_bytes: DEFAULT_MAX_BODY_SIZE_BYTES,
            request_timeout: None,
            shutdown_drain_timeout: Some(Duration::from_secs(10)),
        }
    }
}

pub struct WebApplicationBuilder {
    host_builder: HostApplicationBuilder,
    server_options: HttpServerOptions,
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

    pub fn with_settings(settings: HostApplicationBuilderSettings) -> Self {
        Self::with_host_builder(HostApplicationBuilder::with_settings(settings))
    }

    fn with_host_builder(host_builder: HostApplicationBuilder) -> Self {
        Self {
            host_builder,
            server_options: HttpServerOptions::default(),
            cors_options: CorsOptions::new(),
            forwarded_options: ForwardedHeadersOptions::default(),
            rate_limiter_options: RateLimiterOptions::new(),
            problem_options: ProblemDetailsOptions::default(),
            exception_options: ExceptionHandlerOptions::default(),
            exception_handlers: Vec::new(),
        }
    }

    pub fn services(&mut self) -> &mut ServiceCollection {
        &mut self.host_builder.services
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

    pub fn try_build(self) -> WebResult<WebApplication> {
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
            middleware: Vec::new(),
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

#[derive(Clone)]
pub struct WebApplication {
    host: Arc<AsyncMutex<Host>>,
    services: ServiceProvider,
    configuration: Configuration,
    environment: HostEnvironment,
    lifetime: HostApplicationLifetime,
    router: Router,
    middleware: Vec<Middleware>,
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

    pub fn builder_with_settings(
        settings: HostApplicationBuilderSettings,
    ) -> WebApplicationBuilder {
        WebApplicationBuilder::with_settings(settings)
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

    pub async fn start_host(&self) -> WebResult<()> {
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

    pub fn use_middleware<F, Fut>(&mut self, middleware: F) -> &mut Self
    where
        F: Fn(RequestContext, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.middleware.push(boxed_middleware(middleware));
        self
    }

    pub fn use_service_middleware<M>(&mut self) -> &mut Self
    where
        M: MiddlewareService,
    {
        self.middleware.push(service_middleware::<M>());
        self
    }

    pub fn use_cors(&mut self) -> &mut Self {
        let options = self.cors_options.clone();
        self.middleware.push(cors_middleware(None, options));
        self
    }

    pub fn use_cors_policy(&mut self, policy_name: impl Into<String>) -> &mut Self {
        let options = self.cors_options.clone();
        self.middleware
            .push(cors_middleware(Some(policy_name.into()), options));
        self
    }

    pub fn use_forwarded_headers(&mut self) -> &mut Self {
        let options = self.forwarded_options.clone();
        self.middleware.push(forwarded_headers_middleware(options));
        self
    }

    pub fn use_http_logging(&mut self) -> &mut Self {
        self.use_http_logging_with(HttpLoggingOptions::default())
    }

    pub fn use_http_logging_with(&mut self, options: HttpLoggingOptions) -> &mut Self {
        self.middleware.push(http_logging_middleware(options));
        self
    }

    pub fn use_rate_limiter(&mut self) -> &mut Self {
        let options = self.rate_limiter_options.clone();
        self.middleware.push(rate_limiter_middleware(options));
        self
    }

    pub fn group(&mut self, prefix: &str) -> RouteGroup<'_> {
        RouteGroup::new(self, prefix)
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

    pub async fn run(self, addr: impl Into<SocketAddr>) -> WebResult<()> {
        let shutdown = CancellationToken::new();
        let signal = shutdown.clone();

        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal.cancel();
            }
        });

        self.run_with_shutdown(addr, shutdown).await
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
        let listener = TcpListener::bind(addr.into()).await?;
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
        let (parts, body) = request.into_parts();
        let is_head = parts.method == Method::HEAD;
        let request_token = parent_shutdown.child_token();
        let timed_out = Arc::new(AtomicBool::new(false));

        let (route, endpoint_metadata, params, ordered_params) = match self
            .router
            .route(&parts.method, parts.uri.path())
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
            RouteMatch::Options(allowed) => (
                RouteResolution::Options(allowed),
                None,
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

        let body_result = collect_bounded_body(
            body,
            &parts.headers,
            self.server_options.max_body_size_bytes,
        )
        .await;

        let body_bytes = match &body_result {
            Ok(bytes) => bytes.clone(),
            Err(_) => Bytes::new(),
        };

        let client_ip = peer_addr.map(|addr| addr.ip().to_string()).or_else(|| {
            parts
                .headers
                .get("x-remote-addr")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        });

        let context = RequestContext::new(
            parts.method,
            parts.uri,
            params,
            ordered_params,
            parts.headers,
            body_bytes,
            self.services.create_scope(),
            endpoint_metadata,
            client_ip,
            request_token.clone(),
            timed_out.clone(),
        );

        let pipeline_result: WebResult<WebResponse> = match body_result {
            Err(body_err) => Err(body_err),
            Ok(_) => {
                let terminal: Handler = Arc::new(move |context| {
                    let route = route.clone();

                    Box::pin(async move {
                        match route {
                            RouteResolution::Found(handler) => handler(context).await,
                            RouteResolution::MethodNotAllowed(allowed) => {
                                Err(WebError::MethodNotAllowed(allowed))
                            }
                            RouteResolution::Options(allowed) => Ok(options_response(allowed)),
                            RouteResolution::BadRequest(message) => {
                                Err(WebError::BadRequest(message))
                            }
                            RouteResolution::NotFound => Err(WebError::NotFound(format!(
                                "no route registered for {} {}",
                                context.method(),
                                context.path()
                            ))),
                        }
                    })
                });

                let pipeline = compose(terminal, &self.middleware);
                let execution = futures_catch_unwind(pipeline(context.clone()));

                match self.server_options.request_timeout {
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
                                timed_out.store(true, Ordering::SeqCst);
                                request_token.cancel();
                                Err(WebError::Timeout)
                            }
                        }
                    }
                    None => match execution.await {
                        Ok(result) => result,
                        Err(panic_payload) => {
                            Err(WebError::Panic(panic_payload_message(panic_payload)))
                        }
                    },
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

        let final_response = if is_head {
            without_body(response)
        } else {
            response
        };

        context.run_on_completed().await;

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

    pub async fn run(self) -> WebResult<()> {
        let shutdown = CancellationToken::new();
        let signal = shutdown.clone();

        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal.cancel();
            }
        });

        self.run_with_shutdown(shutdown).await
    }

    pub async fn run_with_shutdown(self, shutdown: CancellationToken) -> WebResult<()> {
        self.app.start_host().await?;

        let drain_timeout = self.app.server_options.shutdown_drain_timeout;
        let graceful = GracefulShutdown::new();
        let app_stopping = self.app.lifetime().application_stopping().clone();

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = app_stopping.cancelled() => break,
                accepted = self.listener.accept() => {
                    let (stream, peer_addr) = accepted?;
                    let io = TokioIo::new(stream);
                    let application = self.app.clone();
                    let conn_shutdown = shutdown.clone();

                    let service = service_fn(move |request| {
                        let application = application.clone();
                        let req_shutdown = conn_shutdown.clone();
                        async move {
                            Ok::<_, std::convert::Infallible>(
                                application
                                    .handle_with_peer_and_shutdown(
                                        request,
                                        Some(peer_addr),
                                        &req_shutdown,
                                    )
                                    .await,
                            )
                        }
                    });

                    let connection = http1::Builder::new().serve_connection(io, service);
                    let connection = graceful.watch(connection);

                    tokio::spawn(async move {
                        if let Err(error) = connection.await {
                            eprintln!("connection error: {error}");
                        }
                    });
                }
            }
        }

        drop(self.listener);
        match drain_timeout {
            Some(timeout) => {
                let _ = tokio::time::timeout(timeout, graceful.shutdown()).await;
            }
            None => {
                graceful.shutdown().await;
            }
        }

        let stop_res = self.app.stop_host().await;
        if let Some(fatal) = self.app.lifetime().take_fatal_error() {
            return Err(WebError::Service(fatal));
        }
        stop_res
    }
}

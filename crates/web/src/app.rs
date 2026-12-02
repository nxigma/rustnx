use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body::Body;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tsnx_hosting::{CancellationToken, ServiceCollection, ServiceProvider};

use crate::context::RequestContext;
use crate::endpoint::Endpoint;
use crate::error::{WebError, WebResult};
use crate::extract::EndpointHandler;
use crate::filter::EndpointFilterRegistration;
use crate::group::RouteGroup;
use crate::metadata::{RouteHandlerBuilder, RouteMetadata};
use crate::middleware::{
    Middleware, MiddlewareService, Next, boxed_middleware, compose, service_middleware,
};
use crate::response::{Results, WebResponse};
use crate::router::{EndpointInfo, EndpointInvoker, Handler, RouteId, RouteMatch, Router};

pub struct WebApplicationBuilder {
    services: ServiceCollection,
}

impl Default for WebApplicationBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl WebApplicationBuilder {
    pub fn new() -> Self {
        Self {
            services: ServiceCollection::new(),
        }
    }

    pub fn services(&mut self) -> &mut ServiceCollection {
        &mut self.services
    }

    pub fn build(self) -> WebApplication {
        WebApplication {
            services: ServiceProvider::new(self.services),
            router: Router::new(),
            middleware: Vec::new(),
        }
    }
}

#[derive(Clone)]
pub struct WebApplication {
    services: ServiceProvider,
    router: Router,
    middleware: Vec<Middleware>,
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

    pub fn services(&self) -> &ServiceProvider {
        &self.services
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
        let listener = TcpListener::bind(addr.into()).await?;
        let application = Arc::new(self);
        let graceful = GracefulShutdown::new();

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    let io = TokioIo::new(stream);
                    let application = application.clone();

                    let service = service_fn(move |request| {
                        let application = application.clone();
                        async move {
                            Ok::<_, std::convert::Infallible>(application.handle(request).await)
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

        drop(listener);
        graceful.shutdown().await;
        Ok(())
    }

    pub async fn handle<B>(&self, request: Request<B>) -> WebResponse
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Debug,
    {
        let (parts, body) = request.into_parts();
        let is_head = parts.method == Method::HEAD;

        let body = match body.collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(error) => {
                return WebError::BadRequest(format!("failed to read request body: {error:?}"))
                    .into_response();
            }
        };

        let (route, params, ordered_params) =
            match self.router.route(&parts.method, parts.uri.path()) {
                RouteMatch::Found {
                    handler,
                    params,
                    ordered_params,
                } => (RouteResolution::Found(handler), params, ordered_params),
                RouteMatch::MethodNotAllowed(allowed) => (
                    RouteResolution::MethodNotAllowed(allowed),
                    HashMap::new(),
                    Vec::new(),
                ),
                RouteMatch::Options(allowed) => (
                    RouteResolution::Options(allowed),
                    HashMap::new(),
                    Vec::new(),
                ),
                RouteMatch::BadRequest(message) => (
                    RouteResolution::BadRequest(message),
                    HashMap::new(),
                    Vec::new(),
                ),
                RouteMatch::NotFound => (RouteResolution::NotFound, HashMap::new(), Vec::new()),
            };

        let context = RequestContext::new(
            parts.method,
            parts.uri,
            params,
            ordered_params,
            parts.headers,
            body,
            self.services.create_scope(),
        );

        let terminal: Handler = Arc::new(move |context| {
            let route = route.clone();

            Box::pin(async move {
                match route {
                    RouteResolution::Found(handler) => handler(context).await,
                    RouteResolution::MethodNotAllowed(allowed) => Ok(method_not_allowed(allowed)),
                    RouteResolution::Options(allowed) => Ok(options_response(allowed)),
                    RouteResolution::BadRequest(message) => Err(WebError::BadRequest(message)),
                    RouteResolution::NotFound => Err(WebError::NotFound(format!(
                        "no route registered for {} {}",
                        context.method(),
                        context.path()
                    ))),
                }
            })
        });

        let pipeline = compose(terminal, &self.middleware);

        let response = match pipeline(context).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };

        if is_head {
            without_body(response)
        } else {
            response
        }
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

    pub(crate) fn add_route_filter(&mut self, id: &RouteId, filter: EndpointFilterRegistration) {
        self.router.add_filter(id, filter);
    }

    pub(crate) fn metadata_by_id(&self, id: &RouteId) -> &RouteMetadata {
        self.router.metadata_by_id(id)
    }

    pub(crate) fn metadata_mut(&mut self, id: &RouteId) -> &mut RouteMetadata {
        self.router.metadata_mut(id)
    }

    pub(crate) fn route_name_in_use(&self, name: &str, except: &RouteId) -> bool {
        self.router.name_in_use(name, Some(except))
    }
}

fn method_not_allowed(allowed: Vec<&'static str>) -> WebResponse {
    let mut response = Results::problem(
        StatusCode::METHOD_NOT_ALLOWED,
        "Method Not Allowed",
        format!("allowed methods: {}", allowed.join(", ")),
    );

    set_allow_header(&mut response, &allowed);
    response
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
    *response.body_mut() = Full::new(Bytes::new());
    response
}

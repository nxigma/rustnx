use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body::Body;
use http_body_util::BodyExt;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tsnx_hosting::{CancellationToken, ServiceCollection, ServiceProvider};

use crate::context::RequestContext;
use crate::error::{WebError, WebResult};
use crate::response::{Results, WebResponse};
use crate::router::{Handler, RouteMatch, Router};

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
        }
    }
}

#[derive(Clone)]
pub struct WebApplication {
    services: ServiceProvider,
    router: Router,
}

impl WebApplication {
    pub fn builder() -> WebApplicationBuilder {
        WebApplicationBuilder::new()
    }

    pub fn services(&self) -> &ServiceProvider {
        &self.services
    }

    pub fn map_get<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<&mut Self>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::GET, path, handler)
    }

    pub fn map_post<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<&mut Self>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::POST, path, handler)
    }

    pub fn map_put<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<&mut Self>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::PUT, path, handler)
    }

    pub fn map_patch<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<&mut Self>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::PATCH, path, handler)
    }

    pub fn map_delete<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<&mut Self>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::DELETE, path, handler)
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

        let body = match body.collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(error) => {
                return WebError::BadRequest(format!("failed to read request body: {error:?}"))
                    .into_response();
            }
        };

        let (handler, params) = match self.router.route(&parts.method, parts.uri.path()) {
            RouteMatch::Found { handler, params } => (handler.clone(), params),
            RouteMatch::MethodNotAllowed(allowed) => {
                return method_not_allowed(allowed);
            }
            RouteMatch::NotFound => {
                return WebError::NotFound(format!(
                    "no route registered for {} {}",
                    parts.method,
                    parts.uri.path()
                ))
                .into_response();
            }
        };

        let context = RequestContext::new(
            parts.method,
            parts.uri,
            params,
            parts.headers,
            body,
            self.services.create_scope(),
        );

        match handler(context).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        }
    }

    fn map<F, Fut>(&mut self, method: Method, path: &str, handler: F) -> WebResult<&mut Self>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |context| Box::pin(handler(context)));

        self.router
            .add(method, path, handler)
            .map_err(|error| WebError::Internal(error.to_string()))?;

        Ok(self)
    }
}

fn method_not_allowed(allowed: Vec<&'static str>) -> WebResponse {
    let mut response = Results::problem(
        StatusCode::METHOD_NOT_ALLOWED,
        "Method Not Allowed",
        format!("allowed methods: {}", allowed.join(", ")),
    );

    if let Ok(value) = header::HeaderValue::from_str(&allowed.join(", ")) {
        response.headers_mut().insert(header::ALLOW, value);
    }

    response
}

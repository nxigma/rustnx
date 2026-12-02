use std::any::Any;
use std::future::Future;
use std::sync::Arc;

use crate::context::RequestContext;
use crate::error::WebResult;
use crate::response::WebResponse;
use crate::router::{BoxFuture, Handler};

#[derive(Clone)]
pub struct Next {
    handler: Handler,
}

impl Next {
    pub fn new(handler: Handler) -> Self {
        Self { handler }
    }

    pub async fn run(&self, context: RequestContext) -> WebResult<WebResponse> {
        (self.handler)(context).await
    }
}

pub trait MiddlewareService: Any + Send + Sync + 'static {
    fn invoke(&self, context: RequestContext, next: Next) -> BoxFuture;
}

pub type Middleware = Arc<dyn Fn(RequestContext, Next) -> BoxFuture + Send + Sync>;

pub fn boxed_middleware<F, Fut>(middleware: F) -> Middleware
where
    F: Fn(RequestContext, Next) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
{
    Arc::new(move |context, next| Box::pin(middleware(context, next)))
}

pub fn service_middleware<M>() -> Middleware
where
    M: MiddlewareService,
{
    Arc::new(|context, next| {
        Box::pin(async move {
            let instance = context.services().get::<M>()?;
            instance.invoke(context, next).await
        })
    })
}

pub fn compose(handler: Handler, middleware: &[Middleware]) -> Handler {
    middleware
        .iter()
        .rev()
        .fold(handler, |next_handler, middleware| {
            let middleware = middleware.clone();
            let next = Next::new(next_handler);

            let handler: Handler = Arc::new(move |context| {
                let middleware = middleware.clone();
                let next = next.clone();

                Box::pin(async move { middleware(context, next).await })
            });

            handler
        })
}

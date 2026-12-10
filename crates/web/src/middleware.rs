use std::any::Any;
use std::future::Future;
use std::sync::Arc;

use crate::context::RequestContext;
use crate::error::WebResult;
use crate::response::WebResponse;
use crate::router::{BoxFuture, Handler};

/// The rest of a middleware pipeline.
///
/// A pipeline is an immutable, shared slice of middleware plus the terminal handler. `Next`
/// only carries the position in that slice, so building and advancing it allocates nothing.
#[derive(Clone)]
pub struct Next {
    chain: Option<Arc<[Middleware]>>,
    index: usize,
    terminal: Handler,
}

impl Next {
    pub fn new(handler: Handler) -> Self {
        Self {
            chain: None,
            index: 0,
            terminal: handler,
        }
    }

    pub(crate) fn chain(chain: Arc<[Middleware]>, terminal: Handler) -> Self {
        Self {
            chain: Some(chain),
            index: 0,
            terminal,
        }
    }

    pub async fn run(&self, context: RequestContext) -> WebResult<WebResponse> {
        self.clone().call(context).await
    }

    /// Invokes the next middleware (or the terminal handler) without an extra boxed wrapper.
    pub(crate) fn call(self, context: RequestContext) -> BoxFuture {
        match &self.chain {
            Some(chain) if self.index < chain.len() => {
                let middleware = Arc::clone(&chain[self.index]);
                let next = Self {
                    chain: self.chain,
                    index: self.index + 1,
                    terminal: self.terminal,
                };
                middleware(context, next)
            }
            _ => (self.terminal)(context),
        }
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

/// Wraps `handler` in `middleware` (outermost first). Call this once at build time: the
/// returned handler only clones two `Arc`s per request.
pub fn compose(handler: Handler, middleware: &[Middleware]) -> Handler {
    if middleware.is_empty() {
        return handler;
    }
    let chain: Arc<[Middleware]> = middleware.into();
    Arc::new(move |context| Next::chain(Arc::clone(&chain), Arc::clone(&handler)).call(context))
}

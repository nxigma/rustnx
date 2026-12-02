use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::context::RequestContext;
use crate::error::{WebError, WebResult};
use crate::response::WebResponse;

pub type FilterFuture = Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send>>;
pub type FilterDelegate = Arc<dyn Fn(EndpointFilterContext) -> FilterFuture + Send + Sync>;

pub struct EndpointFilterContext {
    request: RequestContext,
    arguments: Vec<Box<dyn Any + Send + Sync>>,
}

impl EndpointFilterContext {
    pub(crate) fn new(request: RequestContext, arguments: Vec<Box<dyn Any + Send + Sync>>) -> Self {
        Self { request, arguments }
    }

    pub fn context(&self) -> &RequestContext {
        &self.request
    }

    pub fn arguments_len(&self) -> usize {
        self.arguments.len()
    }

    pub fn argument<T>(&self, index: usize) -> Option<&T>
    where
        T: Any + Send + Sync + 'static,
    {
        self.arguments.get(index)?.downcast_ref::<T>()
    }

    pub fn argument_mut<T>(&mut self, index: usize) -> Option<&mut T>
    where
        T: Any + Send + Sync + 'static,
    {
        self.arguments.get_mut(index)?.downcast_mut::<T>()
    }

    pub(crate) fn into_parts(self) -> (RequestContext, Vec<Box<dyn Any + Send + Sync>>) {
        (self.request, self.arguments)
    }
}

#[derive(Clone)]
pub struct FilterNext {
    delegate: FilterDelegate,
    called: Arc<AtomicBool>,
}

impl FilterNext {
    pub(crate) fn new(delegate: FilterDelegate) -> Self {
        Self {
            delegate,
            called: Arc::new(AtomicBool::new(false)),
        }
    }

    pub async fn run(&self, context: EndpointFilterContext) -> WebResult<WebResponse> {
        if self.called.swap(true, Ordering::SeqCst) {
            return Err(WebError::Internal(
                "invalid operation: next.run() was already called within this endpoint filter"
                    .to_string(),
            ));
        }

        (self.delegate)(context).await
    }
}

pub trait EndpointFilter: Send + Sync + 'static {
    fn invoke(&self, context: EndpointFilterContext, next: FilterNext) -> FilterFuture;
}

type FilterResolver =
    Arc<dyn Fn(&RequestContext) -> WebResult<Arc<dyn EndpointFilter>> + Send + Sync>;

#[derive(Clone)]
pub(crate) enum EndpointFilterRegistration {
    Instance(Arc<dyn EndpointFilter>),
    Service(FilterResolver),
}

impl EndpointFilterRegistration {
    pub(crate) fn from_fn<F, Fut>(filter: F) -> Self
    where
        F: Fn(EndpointFilterContext, FilterNext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        Self::Instance(Arc::new(ClosureEndpointFilter { filter }))
    }

    pub(crate) fn from_instance<F>(filter: F) -> Self
    where
        F: EndpointFilter,
    {
        Self::Instance(Arc::new(filter))
    }

    pub(crate) fn from_service<F>() -> Self
    where
        F: EndpointFilter,
    {
        Self::Service(Arc::new(|context| {
            let service = context.services().get::<F>()?;
            Ok(service as Arc<dyn EndpointFilter>)
        }))
    }

    fn resolve(&self, context: &RequestContext) -> WebResult<Arc<dyn EndpointFilter>> {
        match self {
            Self::Instance(filter) => Ok(filter.clone()),
            Self::Service(resolver) => resolver(context),
        }
    }
}

struct ClosureEndpointFilter<F> {
    filter: F,
}

impl<F, Fut> EndpointFilter for ClosureEndpointFilter<F>
where
    F: Fn(EndpointFilterContext, FilterNext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
{
    fn invoke(&self, context: EndpointFilterContext, next: FilterNext) -> FilterFuture {
        Box::pin((self.filter)(context, next))
    }
}

pub(crate) fn compose_filters(
    terminal: FilterDelegate,
    filters: &[EndpointFilterRegistration],
) -> FilterDelegate {
    filters.iter().rev().fold(terminal, |next_delegate, item| {
        let item = item.clone();

        Arc::new(move |context: EndpointFilterContext| {
            let item = item.clone();
            let guarded_next = FilterNext::new(next_delegate.clone());

            Box::pin(async move {
                let resolved = item.resolve(context.context())?;
                resolved.invoke(context, guarded_next).await
            })
        })
    })
}

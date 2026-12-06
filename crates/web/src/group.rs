use std::any::Any;
use std::future::Future;

use http::{Method, StatusCode};

use crate::app::WebApplication;
use crate::context::RequestContext;
use crate::cors::CorsEndpointMetadata;
use crate::error::WebResult;
use crate::extract::EndpointHandler;
use crate::filter::{
    EndpointFilter, EndpointFilterContext, EndpointFilterRegistration, FilterNext,
};
use crate::metadata::{
    PROBLEM_JSON_CONTENT_TYPE, ProblemDetails, ProducesMetadata, RouteHandlerBuilder,
    RouteMetadata, SchemaMetadata,
};
use crate::middleware::{
    Middleware, MiddlewareService, Next, boxed_middleware, service_middleware,
};
use crate::rate_limit::RateLimitEndpointMetadata;
use crate::response::WebResponse;

pub struct RouteGroup<'a> {
    app: &'a mut WebApplication,
    prefix: String,
    middleware: Vec<Middleware>,
    filters: Vec<EndpointFilterRegistration>,
    metadata: RouteMetadata,
}

impl<'a> RouteGroup<'a> {
    pub(crate) fn new(app: &'a mut WebApplication, prefix: &str) -> Self {
        Self {
            app,
            prefix: normalize_prefix(prefix),
            middleware: Vec::new(),
            filters: Vec::new(),
            metadata: RouteMetadata::default(),
        }
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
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

    pub fn add_endpoint_filter<F, Fut>(&mut self, filter: F) -> &mut Self
    where
        F: Fn(EndpointFilterContext, FilterNext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.filters
            .push(EndpointFilterRegistration::from_fn(filter));
        self
    }

    pub fn add_endpoint_filter_instance<F>(&mut self, filter: F) -> &mut Self
    where
        F: EndpointFilter,
    {
        self.filters
            .push(EndpointFilterRegistration::from_instance(filter));
        self
    }

    pub fn add_endpoint_filter_service<F>(&mut self) -> &mut Self
    where
        F: EndpointFilter,
    {
        self.filters
            .push(EndpointFilterRegistration::from_service::<F>());
        self
    }

    pub fn with_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        self.metadata.add_tag(tag);
        self
    }

    pub fn with_tags<I, S>(&mut self, tags: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for tag in tags {
            self.with_tag(tag);
        }

        self
    }

    pub fn with_summary(&mut self, summary: impl Into<String>) -> &mut Self {
        self.metadata.summary = Some(summary.into());
        self
    }

    pub fn with_description(&mut self, description: impl Into<String>) -> &mut Self {
        self.metadata.description = Some(description.into());
        self
    }

    pub fn with_metadata<T>(&mut self, key: impl Into<String>, value: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        self.metadata.insert_metadata(key, value);
        self
    }

    pub fn with_metadata_map<I, K, T>(&mut self, entries: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, T)>,
        K: Into<String>,
        T: Any + Send + Sync + 'static,
    {
        self.metadata.insert_metadata_map(entries);
        self
    }

    pub fn with_typed_metadata<T>(&mut self, value: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        self.metadata.insert_typed_metadata(value);
        self
    }

    pub fn produces(&mut self, status: StatusCode) -> &mut Self {
        self.metadata.add_produces(ProducesMetadata {
            status,
            content_type: None,
            schema: None,
        });
        self
    }

    pub fn produces_with_content_type(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        self.metadata.add_produces(ProducesMetadata {
            status,
            content_type: Some(content_type.into()),
            schema: None,
        });
        self
    }

    pub fn produces_schema<T: 'static>(&mut self, status: StatusCode) -> &mut Self {
        self.metadata.add_produces(ProducesMetadata {
            status,
            content_type: None,
            schema: Some(SchemaMetadata::of::<T>()),
        });
        self
    }

    pub fn produces_typed<T: 'static>(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        self.metadata.add_produces(ProducesMetadata {
            status,
            content_type: Some(content_type.into()),
            schema: Some(SchemaMetadata::of::<T>()),
        });
        self
    }

    pub fn produces_problem(&mut self, status: StatusCode) -> &mut Self {
        self.produces_typed::<ProblemDetails>(status, PROBLEM_JSON_CONTENT_TYPE)
    }

    pub fn require_cors(&mut self) -> &mut Self {
        self.with_typed_metadata(CorsEndpointMetadata::Enabled(None))
    }

    pub fn require_cors_policy(&mut self, policy_name: impl Into<String>) -> &mut Self {
        self.with_typed_metadata(CorsEndpointMetadata::Enabled(Some(policy_name.into())))
    }

    pub fn disable_cors(&mut self) -> &mut Self {
        self.with_typed_metadata(CorsEndpointMetadata::Disabled)
    }

    pub fn require_rate_limiting(&mut self) -> &mut Self {
        self.with_typed_metadata(RateLimitEndpointMetadata::Enabled(None))
    }

    pub fn require_rate_limiting_policy(&mut self, policy_name: impl Into<String>) -> &mut Self {
        self.with_typed_metadata(RateLimitEndpointMetadata::Enabled(Some(policy_name.into())))
    }

    pub fn disable_rate_limiting(&mut self) -> &mut Self {
        self.with_typed_metadata(RateLimitEndpointMetadata::Disabled)
    }

    pub fn register_startup_check<K: 'static, F>(&mut self, check: F) -> &mut Self
    where
        F: Fn(&WebApplication) -> WebResult<()> + Send + Sync + 'static,
    {
        self.app.register_startup_check::<K, F>(check);
        self
    }

    pub fn group(&mut self, prefix: &str) -> RouteGroup<'_> {
        RouteGroup {
            app: &mut *self.app,
            prefix: join_path(&self.prefix, &normalize_prefix(prefix)),
            middleware: self.middleware.clone(),
            filters: self.filters.clone(),
            metadata: self.metadata.clone(),
        }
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

    fn map<H, Args>(
        &mut self,
        method: Method,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: EndpointHandler<Args>,
    {
        let mut route_metadata = RouteMetadata::default();
        H::describe_request(&mut route_metadata)?;
        route_metadata.apply_defaults_from(&self.metadata);

        let invoker = handler.into_invoker();
        let path = join_path(&self.prefix, path);
        let id = self.app.register_endpoint(
            method,
            &path,
            invoker,
            self.middleware.clone(),
            self.filters.clone(),
            route_metadata,
        )?;

        Ok(RouteHandlerBuilder::new(&mut *self.app, id))
    }
}

pub(crate) fn normalize_prefix(prefix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');

    if prefix.is_empty() {
        String::new()
    } else if prefix.starts_with('/') {
        prefix.to_string()
    } else {
        format!("/{prefix}")
    }
}

pub(crate) fn join_path(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    let path = path.trim_start_matches('/');

    match (prefix.is_empty(), path.is_empty()) {
        (true, true) => "/".to_string(),
        (true, false) => format!("/{path}"),
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}/{path}"),
    }
}

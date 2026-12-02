use std::future::Future;
use std::sync::Arc;

use http::Method;

use crate::app::WebApplication;
use crate::context::RequestContext;
use crate::error::WebResult;
use crate::metadata::{RouteHandlerBuilder, push_unique_tag};
use crate::middleware::{Middleware, Next, boxed_middleware, compose};
use crate::response::WebResponse;
use crate::router::Handler;

pub struct RouteGroup<'a> {
    app: &'a mut WebApplication,
    prefix: String,
    middleware: Vec<Middleware>,
    tags: Vec<String>,
}

impl<'a> RouteGroup<'a> {
    pub(crate) fn new(app: &'a mut WebApplication, prefix: &str) -> Self {
        Self {
            app,
            prefix: normalize_prefix(prefix),
            middleware: Vec::new(),
            tags: Vec::new(),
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

    pub fn with_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        push_unique_tag(&mut self.tags, tag);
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

    pub fn group(&mut self, prefix: &str) -> RouteGroup<'_> {
        RouteGroup {
            app: &mut *self.app,
            prefix: join_path(&self.prefix, &normalize_prefix(prefix)),
            middleware: self.middleware.clone(),
            tags: self.tags.clone(),
        }
    }

    pub fn map_get<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::GET, path, handler)
    }

    pub fn map_head<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::HEAD, path, handler)
    }

    pub fn map_post<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::POST, path, handler)
    }

    pub fn map_put<F, Fut>(&mut self, path: &str, handler: F) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::PUT, path, handler)
    }

    pub fn map_patch<F, Fut>(
        &mut self,
        path: &str,
        handler: F,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::PATCH, path, handler)
    }

    pub fn map_options<F, Fut>(
        &mut self,
        path: &str,
        handler: F,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::OPTIONS, path, handler)
    }

    pub fn map_delete<F, Fut>(
        &mut self,
        path: &str,
        handler: F,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.map(Method::DELETE, path, handler)
    }

    fn map<F, Fut>(
        &mut self,
        method: Method,
        path: &str,
        handler: F,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |context| Box::pin(handler(context)));
        let handler = compose(handler, &self.middleware);
        let path = join_path(&self.prefix, path);
        let id = self.app.register(method, &path, handler)?;

        for tag in &self.tags {
            self.app.metadata_mut(&id).add_tag(tag.clone());
        }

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

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http::{HeaderValue, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::RequestContext;
use crate::error::{
    BindingIssue, REQUEST_BINDING_PROBLEM_TITLE, REQUEST_BINDING_PROBLEM_TYPE,
    TIMEOUT_PROBLEM_TYPE, WebError, WebResult, group_binding_errors,
};
use crate::response::{IntoResponse, WebBody, WebResponse};

pub const PROBLEM_JSON_CONTENT_TYPE: &str = "application/problem+json";
const PROBLEM_JSON_HEADER: &str = "application/problem+json; charset=utf-8";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub type_uri: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

impl ProblemDetails {
    pub fn new(status: StatusCode, title: impl Into<String>) -> Self {
        Self {
            type_uri: "about:blank".to_string(),
            title: title.into(),
            status: status.as_u16(),
            detail: None,
            instance: None,
            extensions: BTreeMap::new(),
        }
    }

    pub fn with_type(mut self, type_uri: impl Into<String>) -> Self {
        self.type_uri = type_uri.into();
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_instance(mut self, instance: impl Into<String>) -> Self {
        self.instance = Some(instance.into());
        self
    }

    pub fn with_extension<V: Serialize>(mut self, key: impl Into<String>, value: V) -> Self {
        self.set_extension(key, value);
        self
    }

    pub fn set_extension<V: Serialize>(&mut self, key: impl Into<String>, value: V) {
        let key = key.into();
        if matches!(
            key.as_str(),
            "type" | "title" | "status" | "detail" | "instance"
        ) {
            return;
        }
        if let Ok(serialized) = serde_json::to_value(value) {
            self.extensions.insert(key, serialized);
        }
    }

    pub fn from_binding_issues(issues: &[BindingIssue]) -> Self {
        let errors = group_binding_errors(issues);
        Self::new(StatusCode::BAD_REQUEST, REQUEST_BINDING_PROBLEM_TITLE)
            .with_type(REQUEST_BINDING_PROBLEM_TYPE)
            .with_extension("errors", errors)
            .with_extension("issues", issues)
    }

    pub fn timeout() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "Service Unavailable")
            .with_type(TIMEOUT_PROBLEM_TYPE)
            .with_detail("The request execution timed out.")
    }

    pub fn into_web_response(self) -> WebResponse {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = serde_json::to_vec(&self).unwrap_or_default();
        let mut response = http::Response::new(WebBody::from_bytes(body));
        *response.status_mut() = status;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROBLEM_JSON_HEADER),
        );
        response
    }
}

impl IntoResponse for ProblemDetails {
    fn into_response(self) -> WebResult<WebResponse> {
        Ok(self.into_web_response())
    }
}

pub type ProblemCustomizer = Arc<dyn Fn(&RequestContext, &mut ProblemDetails) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ProblemDetailsOptions {
    customizers: Vec<ProblemCustomizer>,
}

impl ProblemDetailsOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn customize<F>(&mut self, customizer: F) -> &mut Self
    where
        F: Fn(&RequestContext, &mut ProblemDetails) + Send + Sync + 'static,
    {
        self.customizers.push(Arc::new(customizer));
        self
    }

    pub(crate) fn apply(&self, context: &RequestContext, problem: &mut ProblemDetails) {
        for customizer in &self.customizers {
            customizer(context, problem);
        }
    }
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ExceptionHandlerOptions {
    pub include_details: bool,
}

pub type ExceptionHandlerFuture<'a> =
    Pin<Box<dyn Future<Output = WebResult<Option<WebResponse>>> + Send + 'a>>;

pub trait ExceptionHandler: Send + Sync + 'static {
    fn try_handle<'a>(
        &'a self,
        context: &'a RequestContext,
        error: &'a WebError,
    ) -> ExceptionHandlerFuture<'a>;
}

type ExceptionHandlerResolver =
    Arc<dyn Fn(&RequestContext) -> WebResult<Arc<dyn ExceptionHandler>> + Send + Sync>;

#[derive(Clone)]
pub(crate) enum ExceptionHandlerRegistration {
    Instance(Arc<dyn ExceptionHandler>),
    Resolver(ExceptionHandlerResolver),
}

impl ExceptionHandlerRegistration {
    fn resolve(&self, context: &RequestContext) -> WebResult<Arc<dyn ExceptionHandler>> {
        match self {
            Self::Instance(handler) => Ok(handler.clone()),
            Self::Resolver(resolver) => resolver(context),
        }
    }
}

pub(crate) struct ClosureExceptionHandler<F> {
    func: F,
}

impl<F> ClosureExceptionHandler<F> {
    pub(crate) fn new(func: F) -> Self {
        Self { func }
    }
}

impl<F, Fut> ExceptionHandler for ClosureExceptionHandler<F>
where
    F: Fn(RequestContext, Arc<WebError>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = WebResult<Option<WebResponse>>> + Send + 'static,
{
    fn try_handle<'a>(
        &'a self,
        context: &'a RequestContext,
        error: &'a WebError,
    ) -> ExceptionHandlerFuture<'a> {
        // Clone context and wrap a snapshot error reference via shared Arc when invoked
        let fut = (self.func)(context.clone(), Arc::new(error.clone_for_handler()));
        Box::pin(fut)
    }
}

#[derive(Clone, Default)]
pub(crate) struct ExceptionHandlerPipeline {
    handlers: Vec<ExceptionHandlerRegistration>,
    options: ExceptionHandlerOptions,
}

impl ExceptionHandlerPipeline {
    pub(crate) fn new(
        handlers: Vec<ExceptionHandlerRegistration>,
        options: ExceptionHandlerOptions,
    ) -> Self {
        Self { handlers, options }
    }

    pub(crate) async fn handle(
        &self,
        context: &RequestContext,
        error: WebError,
        problem_options: &ProblemDetailsOptions,
    ) -> WebResponse {
        // Step 1: Cancellation / Timeout boundary must never be swallowed by custom handlers
        if matches!(error, WebError::Timeout) || context.is_timed_out() {
            let mut problem = ProblemDetails::timeout();
            problem_options.apply(context, &mut problem);
            return problem.into_web_response();
        }

        // Step 2: Built-in HTTP protocol & request binding errors map directly to their RFC 9457 status
        if let Some((mut problem, allow_header)) = error.to_protocol_problem() {
            problem_options.apply(context, &mut problem);
            let mut response = problem.into_web_response();
            if let Some(allowed) = allow_header
                && let Ok(value) = HeaderValue::from_str(&allowed.join(", "))
            {
                response.headers_mut().insert(header::ALLOW, value);
            }
            return response;
        }

        // Step 3: Custom ExceptionHandler chain (FIFO) for application / unhandled errors
        for registration in &self.handlers {
            if context.cancellation_token().is_cancelled() {
                if context.is_timed_out() {
                    let mut problem = ProblemDetails::timeout();
                    problem_options.apply(context, &mut problem);
                    return problem.into_web_response();
                }
                break;
            }

            let resolved = match registration.resolve(context) {
                Ok(handler) => handler,
                Err(_) => {
                    return self.fallback_500(
                        context,
                        "An exception handler failed to resolve from request services.",
                        problem_options,
                    );
                }
            };

            match resolved.try_handle(context, &error).await {
                Ok(Some(response)) => {
                    if context.is_timed_out() {
                        let mut problem = ProblemDetails::timeout();
                        problem_options.apply(context, &mut problem);
                        return problem.into_web_response();
                    }
                    return response;
                }
                Ok(None) => continue,
                Err(handler_err) => {
                    return self.fallback_500(context, &handler_err.to_string(), problem_options);
                }
            }
        }

        // Step 4: Fallback 500 Internal Server Error Problem Details
        self.fallback_500(context, &error.to_string(), problem_options)
    }

    fn fallback_500(
        &self,
        context: &RequestContext,
        raw_detail: &str,
        problem_options: &ProblemDetailsOptions,
    ) -> WebResponse {
        tracing::error!(
            method = %context.method(),
            path = %context.path(),
            trace_id = %context.trace_identifier(),
            error = %raw_detail,
            "unhandled internal server error"
        );

        let detail = if self.options.include_details {
            raw_detail.to_string()
        } else {
            "An unexpected internal error occurred.".to_string()
        };

        let mut problem =
            ProblemDetails::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
                .with_detail(detail);
        problem_options.apply(context, &mut problem);
        problem.into_web_response()
    }
}

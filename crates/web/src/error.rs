use std::any::Any;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;

use http::StatusCode;
use rustnx_hosting::DiError;
use serde::Serialize;

use crate::problem::ProblemDetails;
use crate::response::{Results, WebResponse};

pub const REQUEST_BINDING_PROBLEM_TYPE: &str = "https://nxigma.dev/problems/request-binding";
pub const REQUEST_BINDING_PROBLEM_TITLE: &str = "One or more request binding errors occurred.";
pub const VALIDATION_PROBLEM_TYPE: &str = "https://nxigma.dev/problems/validation";
pub const TIMEOUT_PROBLEM_TYPE: &str = "https://nxigma.dev/problems/timeout";

pub trait CustomError: std::error::Error + Send + Sync + 'static {
    fn as_any(&self) -> &(dyn Any + Send + Sync);
}

impl<E> CustomError for E
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BindingSource {
    Body,
    Query,
    Route,
    Header,
}

impl fmt::Display for BindingSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Body => formatter.write_str("body"),
            Self::Query => formatter.write_str("query"),
            Self::Route => formatter.write_str("route"),
            Self::Header => formatter.write_str("header"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindingIssue {
    #[serde(skip_serializing)]
    pub source: BindingSource,
    pub path: String,
    pub code: String,
    pub message: String,
}

impl BindingIssue {
    pub fn new(
        source: BindingSource,
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            source,
            path: path.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WebError {
    #[error("{0}")]
    BadRequest(String),

    #[error("{}", format_binding_issues(.0))]
    Binding(Vec<BindingIssue>),

    #[error("{0}")]
    PayloadTooLarge(String),

    #[error("{0}")]
    UnsupportedMediaType(String),

    #[error("{0}")]
    NotFound(String),

    #[error("allowed methods: {}", .0.join(", "))]
    MethodNotAllowed(Vec<&'static str>),

    #[error("The request execution timed out.")]
    Timeout,

    /// The client did not finish sending the request body within
    /// [`HttpServerOptions::body_read_timeout`](crate::HttpServerOptions::body_read_timeout).
    #[error("The request body was not received in time.")]
    RequestTimeout,

    #[error("{0}")]
    Internal(String),

    #[error("handler panicked: {0}")]
    Panic(String),

    #[error("{0}")]
    Custom(Arc<dyn CustomError>),

    #[error(transparent)]
    Service(#[from] DiError),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Hyper(#[from] hyper::Error),
}

pub type WebResult<T> = std::result::Result<T, WebError>;

impl From<Infallible> for WebError {
    fn from(value: Infallible) -> Self {
        match value {}
    }
}

impl WebError {
    pub fn custom<E>(error: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::Custom(Arc::new(error))
    }

    pub fn downcast_ref<E>(&self) -> Option<&E>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        match self {
            Self::Custom(inner) => (**inner).as_any().downcast_ref::<E>(),
            _ => None,
        }
    }

    pub fn binding_single(
        source: BindingSource,
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Binding(vec![BindingIssue::new(source, path, code, message)])
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) | Self::Binding(_) => StatusCode::BAD_REQUEST,
            Self::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed(_) => StatusCode::METHOD_NOT_ALLOWED,
            Self::Timeout => StatusCode::SERVICE_UNAVAILABLE,
            Self::RequestTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::Internal(_)
            | Self::Panic(_)
            | Self::Custom(_)
            | Self::Service(_)
            | Self::Json(_)
            | Self::Io(_)
            | Self::Hyper(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Binding(_) => REQUEST_BINDING_PROBLEM_TITLE,
            Self::BadRequest(_) => "Bad Request",
            Self::PayloadTooLarge(_) => "Payload Too Large",
            Self::UnsupportedMediaType(_) => "Unsupported Media Type",
            Self::NotFound(_) => "Not Found",
            Self::MethodNotAllowed(_) => "Method Not Allowed",
            Self::Timeout => "Service Unavailable",
            Self::RequestTimeout => "Request Timeout",
            _ => "Internal Server Error",
        }
    }

    pub(crate) fn to_protocol_problem(
        &self,
    ) -> Option<(ProblemDetails, Option<Vec<&'static str>>)> {
        match self {
            Self::Binding(issues) => Some((ProblemDetails::from_binding_issues(issues), None)),
            Self::BadRequest(detail) => Some((
                ProblemDetails::new(StatusCode::BAD_REQUEST, "Bad Request").with_detail(detail),
                None,
            )),
            Self::PayloadTooLarge(detail) => Some((
                ProblemDetails::new(StatusCode::PAYLOAD_TOO_LARGE, "Payload Too Large")
                    .with_detail(detail),
                None,
            )),
            Self::UnsupportedMediaType(detail) => Some((
                ProblemDetails::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Unsupported Media Type")
                    .with_detail(detail),
                None,
            )),
            Self::NotFound(detail) => Some((
                ProblemDetails::new(StatusCode::NOT_FOUND, "Not Found").with_detail(detail),
                None,
            )),
            Self::MethodNotAllowed(allowed) => Some((
                ProblemDetails::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
                    .with_detail(format!("allowed methods: {}", allowed.join(", "))),
                Some(allowed.clone()),
            )),
            Self::Timeout => Some((ProblemDetails::timeout(), None)),
            Self::RequestTimeout => Some((
                ProblemDetails::new(StatusCode::REQUEST_TIMEOUT, "Request Timeout")
                    .with_detail("The request body was not received in time."),
                None,
            )),
            _ => None,
        }
    }

    pub(crate) fn clone_for_handler(&self) -> Self {
        match self {
            Self::BadRequest(msg) => Self::BadRequest(msg.clone()),
            Self::Binding(issues) => Self::Binding(issues.clone()),
            Self::PayloadTooLarge(msg) => Self::PayloadTooLarge(msg.clone()),
            Self::UnsupportedMediaType(msg) => Self::UnsupportedMediaType(msg.clone()),
            Self::NotFound(msg) => Self::NotFound(msg.clone()),
            Self::MethodNotAllowed(allowed) => Self::MethodNotAllowed(allowed.clone()),
            Self::Timeout => Self::Timeout,
            Self::RequestTimeout => Self::RequestTimeout,
            Self::Internal(msg) => Self::Internal(msg.clone()),
            Self::Panic(msg) => Self::Panic(msg.clone()),
            Self::Custom(err) => Self::Custom(err.clone()),
            Self::Service(err) => Self::Service(err.clone()),
            Self::Json(err) => Self::Internal(err.to_string()),
            Self::Io(err) => Self::Internal(err.to_string()),
            Self::Hyper(err) => Self::Internal(err.to_string()),
        }
    }

    pub fn into_response(self) -> WebResponse {
        if let Some((problem, allowed)) = self.to_protocol_problem() {
            let mut response = problem.into_web_response();
            if let Some(allowed) = allowed
                && let Ok(val) = http::HeaderValue::from_str(&allowed.join(", "))
            {
                response.headers_mut().insert(http::header::ALLOW, val);
            }
            return response;
        }

        let status = self.status();
        let title = self.title();
        let detail = self.to_string();
        Results::problem(status, title, detail)
    }
}

pub(crate) fn group_binding_errors(issues: &[BindingIssue]) -> BTreeMap<String, Vec<String>> {
    let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for issue in issues {
        errors
            .entry(issue.path.clone())
            .or_default()
            .push(issue.message.clone());
    }
    errors
}

fn format_binding_issues(issues: &[BindingIssue]) -> String {
    let summary = issues
        .iter()
        .map(|issue| {
            format!(
                "[{}:{}:{}] {}",
                issue.source, issue.path, issue.code, issue.message
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("Request binding failed: {summary}")
}

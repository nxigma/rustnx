use std::collections::BTreeMap;
use std::fmt;

use http::StatusCode;
use serde::Serialize;
use tsnx_hosting::DiError;

use crate::response::{Results, WebResponse};

pub const REQUEST_BINDING_PROBLEM_TYPE: &str = "https://tsnx.dev/problems/request-binding";
pub const REQUEST_BINDING_PROBLEM_TITLE: &str = "One or more request binding errors occurred.";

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
    UnsupportedMediaType(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Internal(String),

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

impl WebError {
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
            Self::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Internal(_) | Self::Service(_) | Self::Json(_) | Self::Io(_) | Self::Hyper(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Binding(_) => REQUEST_BINDING_PROBLEM_TITLE,
            Self::BadRequest(_) => "Bad Request",
            Self::UnsupportedMediaType(_) => "Unsupported Media Type",
            Self::NotFound(_) => "Not Found",
            _ => "Internal Server Error",
        }
    }

    pub fn into_response(self) -> WebResponse {
        match self {
            Self::Binding(issues) => Results::binding_problem(&issues),
            other => {
                let status = other.status();
                let title = other.title();
                let detail = other.to_string();
                Results::problem(status, title, detail)
            }
        }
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

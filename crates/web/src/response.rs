use bytes::Bytes;
use http::{HeaderValue, StatusCode, header};
use http_body_util::Full;
use serde::Serialize;

use crate::error::{WebError, WebResult};

pub type WebResponse = http::Response<Full<Bytes>>;

pub struct Results;

impl Results {
    pub fn ok() -> WebResponse {
        Self::status(StatusCode::OK)
    }

    pub fn status(status: StatusCode) -> WebResponse {
        response(status, Bytes::new(), None)
    }

    pub fn text(status: StatusCode, body: impl Into<Bytes>) -> WebResponse {
        response(
            status,
            body.into(),
            Some(HeaderValue::from_static("text/plain; charset=utf-8")),
        )
    }

    pub fn html(status: StatusCode, body: impl Into<Bytes>) -> WebResponse {
        response(
            status,
            body.into(),
            Some(HeaderValue::from_static("text/html; charset=utf-8")),
        )
    }

    pub fn json<T>(status: StatusCode, value: &T) -> WebResult<WebResponse>
    where
        T: Serialize,
    {
        let body = serde_json::to_vec(value)?;
        Ok(response(
            status,
            Bytes::from(body),
            Some(HeaderValue::from_static("application/json; charset=utf-8")),
        ))
    }

    pub fn created<T>(location: impl AsRef<str>, value: &T) -> WebResult<WebResponse>
    where
        T: Serialize,
    {
        let mut response = Self::json(StatusCode::CREATED, value)?;
        let location = HeaderValue::from_str(location.as_ref())
            .map_err(|error| WebError::Internal(error.to_string()))?;

        response.headers_mut().insert(header::LOCATION, location);
        Ok(response)
    }

    pub fn problem(status: StatusCode, title: &str, detail: impl Into<String>) -> WebResponse {
        let payload = serde_json::json!({
            "type": "about:blank",
            "title": title,
            "status": status.as_u16(),
            "detail": detail.into(),
        });

        let body = serde_json::to_vec(&payload).unwrap_or_default();
        response(
            status,
            Bytes::from(body),
            Some(HeaderValue::from_static(
                "application/problem+json; charset=utf-8",
            )),
        )
    }
}

fn response(status: StatusCode, body: Bytes, content_type: Option<HeaderValue>) -> WebResponse {
    let mut response = http::Response::new(Full::new(body));
    *response.status_mut() = status;

    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }

    response
}

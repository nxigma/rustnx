use std::collections::HashMap;

use bytes::Bytes;
use http::{HeaderMap, Method, Uri};
use serde::de::DeserializeOwned;
use tsnx_hosting::ServiceProvider;

use crate::error::{WebError, WebResult};

pub struct RequestContext {
    method: Method,
    uri: Uri,
    params: HashMap<String, String>,
    headers: HeaderMap,
    body: Bytes,
    services: ServiceProvider,
}

impl RequestContext {
    pub(crate) fn new(
        method: Method,
        uri: Uri,
        params: HashMap<String, String>,
        headers: HeaderMap,
        body: Bytes,
        services: ServiceProvider,
    ) -> Self {
        Self {
            method,
            uri,
            params,
            headers,
            body,
            services,
        }
    }

    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    pub fn path(&self) -> &str {
        self.uri.path()
    }

    pub fn query(&self) -> Option<&str> {
        self.uri.query()
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }

    pub fn params(&self) -> &HashMap<String, String> {
        &self.params
    }

    pub fn header(&self, name: impl AsRef<str>) -> Option<&str> {
        self.headers
            .get(name.as_ref())
            .and_then(|value| value.to_str().ok())
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn body(&self) -> &Bytes {
        &self.body
    }

    pub fn json<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned,
    {
        serde_json::from_slice(&self.body).map_err(|error| WebError::BadRequest(error.to_string()))
    }

    pub fn services(&self) -> &ServiceProvider {
        &self.services
    }
}

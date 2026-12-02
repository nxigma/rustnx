use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderMap, Method, Uri};
use serde::de::DeserializeOwned;
use tsnx_hosting::ServiceProvider;

use crate::error::{WebError, WebResult};
use crate::extract::{FromBody, FromHeader, FromQuery, FromRequest, FromRoute};

#[derive(Clone)]
pub struct RequestContext {
    method: Method,
    uri: Uri,
    params: Arc<HashMap<String, String>>,
    ordered_params: Arc<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
    services: ServiceProvider,
}

impl RequestContext {
    pub(crate) fn new(
        method: Method,
        uri: Uri,
        params: HashMap<String, String>,
        ordered_params: Vec<(String, String)>,
        headers: HeaderMap,
        body: Bytes,
        services: ServiceProvider,
    ) -> Self {
        Self {
            method,
            uri,
            params: Arc::new(params),
            ordered_params: Arc::new(ordered_params),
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

    pub(crate) fn ordered_params(&self) -> &[(String, String)] {
        &self.ordered_params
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

    pub fn bind_body<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromBody::<T>::from_request(self).map(|FromBody(value)| value)
    }

    pub fn bind_query<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromQuery::<T>::from_request(self).map(|FromQuery(value)| value)
    }

    pub fn bind_route<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromRoute::<T>::from_request(self).map(|FromRoute(value)| value)
    }

    pub fn bind_headers<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromHeader::<T>::from_request(self).map(|FromHeader(value)| value)
    }

    pub fn services(&self) -> &ServiceProvider {
        &self.services
    }
}

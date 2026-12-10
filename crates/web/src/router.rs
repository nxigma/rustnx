use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http::Method;
use matchit::Router as MatchitRouter;

use crate::context::RequestContext;
use crate::error::WebResult;
use crate::filter::EndpointFilterRegistration;
use crate::metadata::RouteMetadata;
use crate::middleware::{Middleware, compose};
use crate::response::WebResponse;

pub type BoxFuture = Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send>>;
pub type Handler = Arc<dyn Fn(RequestContext) -> BoxFuture + Send + Sync>;

pub(crate) type InvokerFn =
    Arc<dyn Fn(RequestContext, &[EndpointFilterRegistration]) -> BoxFuture + Send + Sync>;

#[derive(Clone)]
pub struct EndpointInvoker(pub(crate) InvokerFn);

#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    #[error("invalid route pattern {path:?}: {source}")]
    Insert {
        path: String,
        #[source]
        source: matchit::InsertError,
    },

    #[error("unsupported HTTP method {0}")]
    UnsupportedMethod(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteId {
    index: usize,
    method: Method,
}

#[derive(Clone)]
struct Endpoint {
    invoker: EndpointInvoker,
    middleware: Vec<Middleware>,
    filters: Vec<EndpointFilterRegistration>,
    metadata: Arc<RouteMetadata>,
    /// Built from `invoker`, `filters` and `middleware`; rebuilt whenever those change, so the
    /// request path only clones an `Arc`.
    handler: Handler,
}

impl Endpoint {
    fn new(
        invoker: EndpointInvoker,
        middleware: Vec<Middleware>,
        filters: Vec<EndpointFilterRegistration>,
    ) -> Self {
        Self {
            handler: build_handler(&invoker, &filters, &middleware),
            invoker,
            middleware,
            filters,
            metadata: Arc::new(RouteMetadata::default()),
        }
    }

    fn rebuild_handler(&mut self) {
        self.handler = build_handler(&self.invoker, &self.filters, &self.middleware);
    }
}

fn build_handler(
    invoker: &EndpointInvoker,
    filters: &[EndpointFilterRegistration],
    middleware: &[Middleware],
) -> Handler {
    let invoker = invoker.clone();
    let filters: Arc<[EndpointFilterRegistration]> = filters.into();

    let base: Handler = Arc::new(move |context| (invoker.0)(context, &filters));
    compose(base, middleware)
}

#[derive(Clone, Default)]
struct MethodRoutes {
    get: Option<Endpoint>,
    head: Option<Endpoint>,
    post: Option<Endpoint>,
    put: Option<Endpoint>,
    patch: Option<Endpoint>,
    delete: Option<Endpoint>,
    options: Option<Endpoint>,
}

impl MethodRoutes {
    fn slot(&mut self, method: &Method) -> Option<&mut Option<Endpoint>> {
        if method == Method::GET {
            Some(&mut self.get)
        } else if method == Method::HEAD {
            Some(&mut self.head)
        } else if method == Method::POST {
            Some(&mut self.post)
        } else if method == Method::PUT {
            Some(&mut self.put)
        } else if method == Method::PATCH {
            Some(&mut self.patch)
        } else if method == Method::DELETE {
            Some(&mut self.delete)
        } else if method == Method::OPTIONS {
            Some(&mut self.options)
        } else {
            None
        }
    }

    fn endpoint(&self, method: &Method) -> Option<&Endpoint> {
        if method == Method::GET {
            self.get.as_ref()
        } else if method == Method::HEAD {
            self.head.as_ref()
        } else if method == Method::POST {
            self.post.as_ref()
        } else if method == Method::PUT {
            self.put.as_ref()
        } else if method == Method::PATCH {
            self.patch.as_ref()
        } else if method == Method::DELETE {
            self.delete.as_ref()
        } else if method == Method::OPTIONS {
            self.options.as_ref()
        } else {
            None
        }
    }

    fn endpoint_mut(&mut self, method: &Method) -> Option<&mut Endpoint> {
        if method == Method::GET {
            self.get.as_mut()
        } else if method == Method::HEAD {
            self.head.as_mut()
        } else if method == Method::POST {
            self.post.as_mut()
        } else if method == Method::PUT {
            self.put.as_mut()
        } else if method == Method::PATCH {
            self.patch.as_mut()
        } else if method == Method::DELETE {
            self.delete.as_mut()
        } else if method == Method::OPTIONS {
            self.options.as_mut()
        } else {
            None
        }
    }

    fn matched_endpoint(&self, method: &Method) -> Option<&Endpoint> {
        self.endpoint(method)
    }

    fn endpoints(&self) -> impl Iterator<Item = (Method, &Endpoint)> {
        [
            (Method::GET, self.get.as_ref()),
            (Method::HEAD, self.head.as_ref()),
            (Method::POST, self.post.as_ref()),
            (Method::PUT, self.put.as_ref()),
            (Method::PATCH, self.patch.as_ref()),
            (Method::DELETE, self.delete.as_ref()),
            (Method::OPTIONS, self.options.as_ref()),
        ]
        .into_iter()
        .filter_map(|(method, endpoint)| endpoint.map(|endpoint| (method, endpoint)))
    }

    fn preflight_metadata(&self, preflight_method: Option<&Method>) -> Option<Arc<RouteMetadata>> {
        if let Some(target_method) = preflight_method {
            let endpoint = if target_method == Method::HEAD {
                self.head.as_ref().or(self.get.as_ref())
            } else {
                self.matched_endpoint(target_method)
            };
            if let Some(ep) = endpoint {
                return Some(Arc::clone(&ep.metadata));
            }
        }
        self.endpoints()
            .next()
            .map(|(_, ep)| Arc::clone(&ep.metadata))
    }

    fn allowed(&self) -> Vec<&'static str> {
        let mut allowed = Vec::new();

        if self.get.is_some() {
            allowed.push("GET");
        }
        if self.head.is_some() || self.get.is_some() {
            allowed.push("HEAD");
        }
        if self.post.is_some() {
            allowed.push("POST");
        }
        if self.put.is_some() {
            allowed.push("PUT");
        }
        if self.patch.is_some() {
            allowed.push("PATCH");
        }
        if self.delete.is_some() {
            allowed.push("DELETE");
        }

        allowed.push("OPTIONS");
        allowed
    }
}

pub enum RouteMatch {
    Found {
        handler: Handler,
        metadata: Arc<RouteMetadata>,
        params: HashMap<String, String>,
        ordered_params: Vec<(String, String)>,
    },
    MethodNotAllowed(Vec<&'static str>),
    Options {
        allowed: Vec<&'static str>,
        metadata: Option<Arc<RouteMetadata>>,
    },
    BadRequest(String),
    NotFound,
}

#[derive(Clone, Debug)]
pub struct EndpointInfo<'a> {
    method: Method,
    path: &'a str,
    metadata: &'a RouteMetadata,
}

impl<'a> EndpointInfo<'a> {
    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn path(&self) -> &str {
        self.path
    }

    pub fn metadata(&self) -> &'a RouteMetadata {
        self.metadata
    }
}

#[derive(Clone, Default)]
pub struct Router {
    matcher: MatchitRouter<usize>,
    patterns: HashMap<String, usize>,
    paths: Vec<String>,
    routes: Vec<MethodRoutes>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(
        &mut self,
        method: Method,
        path: &str,
        handler: Handler,
    ) -> Result<RouteId, RouterError> {
        let invoker = EndpointInvoker(Arc::new(move |context, _filters| handler(context)));
        self.add_invoker(method, path, invoker, Vec::new(), Vec::new())
    }

    pub(crate) fn add_invoker(
        &mut self,
        method: Method,
        path: &str,
        invoker: EndpointInvoker,
        middleware: Vec<Middleware>,
        filters: Vec<EndpointFilterRegistration>,
    ) -> Result<RouteId, RouterError> {
        let path = normalize_path(path);
        let id_method = method.clone();

        let index = if let Some(index) = self.patterns.get(&path) {
            *index
        } else {
            let index = self.routes.len();
            self.matcher
                .insert(path.clone(), index)
                .map_err(|source| RouterError::Insert {
                    path: path.clone(),
                    source,
                })?;

            self.patterns.insert(path.clone(), index);
            self.paths.push(path);
            self.routes.push(MethodRoutes::default());
            index
        };

        let slot = self.routes[index]
            .slot(&method)
            .ok_or_else(|| RouterError::UnsupportedMethod(method.to_string()))?;

        *slot = Some(Endpoint::new(invoker, middleware, filters));

        Ok(RouteId {
            index,
            method: id_method,
        })
    }

    pub fn route(&self, method: &Method, path: &str) -> RouteMatch {
        self.route_with_preflight(method, path, None)
    }

    pub fn route_with_preflight(
        &self,
        method: &Method,
        path: &str,
        preflight_method: Option<&Method>,
    ) -> RouteMatch {
        let Ok(matched) = self.matcher.at(path) else {
            return RouteMatch::NotFound;
        };

        let Some(routes) = self.routes.get(*matched.value) else {
            return RouteMatch::NotFound;
        };

        let endpoint = if method == Method::HEAD {
            routes.head.as_ref().or(routes.get.as_ref())
        } else if method == Method::OPTIONS {
            routes.options.as_ref()
        } else {
            routes.matched_endpoint(method)
        };

        let Some(endpoint) = endpoint else {
            if method == Method::OPTIONS {
                return RouteMatch::Options {
                    allowed: routes.allowed(),
                    metadata: routes.preflight_metadata(preflight_method),
                };
            }

            return RouteMatch::MethodNotAllowed(routes.allowed());
        };

        let mut params = HashMap::with_capacity(matched.params.len());
        let mut ordered_params = Vec::with_capacity(matched.params.len());

        for (name, value) in matched.params.iter() {
            let value = match decode_param(value) {
                Ok(value) => value,
                Err(error) => return RouteMatch::BadRequest(error),
            };

            let key = name.to_string();
            ordered_params.push((key.clone(), value.clone()));
            params.insert(key, value);
        }

        RouteMatch::Found {
            handler: Arc::clone(&endpoint.handler),
            metadata: Arc::clone(&endpoint.metadata),
            params,
            ordered_params,
        }
    }

    pub fn metadata(&self, method: &Method, path: &str) -> Option<&RouteMetadata> {
        let matched = self.matcher.at(path).ok()?;
        let routes = self.routes.get(*matched.value)?;

        routes.endpoint(method).map(|endpoint| &*endpoint.metadata)
    }

    pub fn metadata_by_id(&self, id: &RouteId) -> &RouteMetadata {
        &self.routes[id.index]
            .endpoint(&id.method)
            .expect("route endpoint missing")
            .metadata
    }

    pub fn metadata_mut(&mut self, id: &RouteId) -> &mut RouteMetadata {
        // Copy-on-write: during setup the Arc is unique, so this does not clone.
        Arc::make_mut(
            &mut self.routes[id.index]
                .endpoint_mut(&id.method)
                .expect("route endpoint missing")
                .metadata,
        )
    }

    pub(crate) fn add_filter(&mut self, id: &RouteId, filter: EndpointFilterRegistration) {
        let endpoint = self.routes[id.index]
            .endpoint_mut(&id.method)
            .expect("route endpoint missing");
        endpoint.filters.push(filter);
        endpoint.rebuild_handler();
    }

    pub fn endpoints(&self) -> Vec<EndpointInfo<'_>> {
        self.routes
            .iter()
            .enumerate()
            .flat_map(|(index, routes)| {
                let path = self.paths[index].as_str();
                routes
                    .endpoints()
                    .map(move |(method, endpoint)| EndpointInfo {
                        method,
                        path,
                        metadata: &endpoint.metadata,
                    })
            })
            .collect()
    }

    pub fn name_in_use(&self, name: &str, except: Option<&RouteId>) -> bool {
        self.routes.iter().enumerate().any(|(index, routes)| {
            routes.endpoints().any(|(method, endpoint)| {
                let id = RouteId { index, method };

                if except == Some(&id) {
                    return false;
                }

                endpoint.metadata.name.as_deref() == Some(name)
            })
        })
    }
}

pub fn normalize_path(path: &str) -> String {
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };

    path.split('/')
        .map(|segment| {
            if let Some(name) = segment.strip_prefix(':') {
                format!("{{{name}}}")
            } else if let Some(name) = segment.strip_prefix('*') {
                format!("{{*{name}}}")
            } else {
                segment.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn decode_param(value: &str) -> Result<String, String> {
    decode_percent(value, false)
}

pub(crate) fn decode_percent(value: &str, plus_as_space: bool) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(format!(
                    "incomplete percent-encoding in route parameter {value:?}"
                ));
            }

            let high = hex_value(bytes[index + 1])
                .ok_or_else(|| format!("invalid percent-encoding in route parameter {value:?}"))?;
            let low = hex_value(bytes[index + 2])
                .ok_or_else(|| format!("invalid percent-encoding in route parameter {value:?}"))?;

            decoded.push((high << 4) | low);
            index += 3;
        } else if plus_as_space && bytes[index] == b'+' {
            decoded.push(b' ');
            index += 1;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8(decoded).map_err(|_| format!("route parameter is not valid UTF-8: {value:?}"))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

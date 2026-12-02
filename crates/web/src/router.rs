use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http::Method;
use matchit::Router as MatchitRouter;

use crate::context::RequestContext;
use crate::error::WebResult;
use crate::response::WebResponse;

pub type BoxFuture = Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send>>;
pub type Handler = Arc<dyn Fn(RequestContext) -> BoxFuture + Send + Sync>;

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

#[derive(Clone, Default)]
struct MethodRoutes {
    get: Option<Handler>,
    head: Option<Handler>,
    post: Option<Handler>,
    put: Option<Handler>,
    patch: Option<Handler>,
    delete: Option<Handler>,
    options: Option<Handler>,
}

impl MethodRoutes {
    fn slot(&mut self, method: &Method) -> Option<&mut Option<Handler>> {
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

    fn handler(&self, method: &Method) -> Option<&Handler> {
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

pub enum RouteMatch<'a> {
    Found {
        handler: &'a Handler,
        params: HashMap<String, String>,
    },
    MethodNotAllowed(Vec<&'static str>),
    Options(Vec<&'static str>),
    BadRequest(String),
    NotFound,
}

#[derive(Clone, Default)]
pub struct Router {
    matcher: MatchitRouter<usize>,
    patterns: HashMap<String, usize>,
    routes: Vec<MethodRoutes>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, method: Method, path: &str, handler: Handler) -> Result<(), RouterError> {
        let path = normalize_path(path);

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

            self.patterns.insert(path, index);
            self.routes.push(MethodRoutes::default());
            index
        };

        let slot = self.routes[index]
            .slot(&method)
            .ok_or_else(|| RouterError::UnsupportedMethod(method.to_string()))?;

        *slot = Some(handler);
        Ok(())
    }

    pub fn route(&self, method: &Method, path: &str) -> RouteMatch<'_> {
        let Ok(matched) = self.matcher.at(path) else {
            return RouteMatch::NotFound;
        };

        let Some(routes) = self.routes.get(*matched.value) else {
            return RouteMatch::NotFound;
        };

        let handler = if method == Method::HEAD {
            routes.head.as_ref().or(routes.get.as_ref())
        } else if method == Method::OPTIONS {
            routes.options.as_ref()
        } else {
            routes.handler(method)
        };

        let Some(handler) = handler else {
            if method == Method::OPTIONS {
                return RouteMatch::Options(routes.allowed());
            }

            return RouteMatch::MethodNotAllowed(routes.allowed());
        };

        let mut params = HashMap::with_capacity(matched.params.len());

        for (name, value) in matched.params.iter() {
            let value = match decode_param(value) {
                Ok(value) => value,
                Err(error) => return RouteMatch::BadRequest(error),
            };

            params.insert(name.to_string(), value);
        }

        RouteMatch::Found { handler, params }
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

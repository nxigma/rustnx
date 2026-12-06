use std::collections::HashMap;
use std::sync::Arc;

use http::{HeaderValue, Method, header};

use crate::context::RequestContext;
use crate::middleware::{Middleware, Next, boxed_middleware};
use crate::response::{Results, WebResponse};

type OriginPredicate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub struct CorsPolicy {
    pub(crate) origins: Vec<String>,
    pub(crate) allow_any_origin: bool,
    pub(crate) origin_predicate: Option<OriginPredicate>,
    pub(crate) methods: Vec<String>,
    pub(crate) allow_any_method: bool,
    pub(crate) headers: Vec<String>,
    pub(crate) allow_any_header: bool,
    pub(crate) exposed_headers: Vec<String>,
    pub(crate) allow_credentials: bool,
    pub(crate) preflight_max_age_seconds: Option<u64>,
}

impl CorsPolicy {
    pub fn builder() -> CorsPolicyBuilder {
        CorsPolicyBuilder::default()
    }

    /// Rejects configurations that would let any website make credentialed requests.
    ///
    /// `allow_any_origin()` combined with `allow_credentials()` would reflect every `Origin`
    /// together with `Access-Control-Allow-Credentials: true`, letting any site read
    /// responses using the victim's cookies. List the trusted origins with `with_origins()`
    /// or `is_origin_allowed()` instead.
    pub fn validate(&self) -> Result<(), InvalidCorsPolicy> {
        if self.allow_any_origin && self.allow_credentials {
            return Err(InvalidCorsPolicy(
                "allow_any_origin() cannot be combined with allow_credentials(); \
                 list trusted origins with with_origins() or is_origin_allowed()"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Error returned when a [`CorsPolicy`] is configured insecurely.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid CORS policy: {0}")]
pub struct InvalidCorsPolicy(pub String);

#[derive(Default)]
pub struct CorsPolicyBuilder {
    policy: CorsPolicy,
}

impl CorsPolicyBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allow_any_origin(&mut self) -> &mut Self {
        self.policy.allow_any_origin = true;
        self
    }

    pub fn with_origins<I, S>(&mut self, origins: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.policy
            .origins
            .extend(origins.into_iter().map(Into::into));
        self
    }

    pub fn is_origin_allowed<F>(&mut self, predicate: F) -> &mut Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.policy.origin_predicate = Some(Arc::new(predicate));
        self
    }

    pub fn allow_any_method(&mut self) -> &mut Self {
        self.policy.allow_any_method = true;
        self
    }

    pub fn with_methods<I, S>(&mut self, methods: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.policy.methods.extend(
            methods
                .into_iter()
                .map(|method| method.into().to_ascii_uppercase()),
        );
        self
    }

    pub fn allow_any_header(&mut self) -> &mut Self {
        self.policy.allow_any_header = true;
        self
    }

    pub fn with_headers<I, S>(&mut self, headers: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.policy
            .headers
            .extend(headers.into_iter().map(Into::into));
        self
    }

    pub fn with_exposed_headers<I, S>(&mut self, headers: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.policy
            .exposed_headers
            .extend(headers.into_iter().map(Into::into));
        self
    }

    pub fn allow_credentials(&mut self) -> &mut Self {
        self.policy.allow_credentials = true;
        self
    }

    pub fn set_preflight_max_age(&mut self, seconds: u64) -> &mut Self {
        self.policy.preflight_max_age_seconds = Some(seconds);
        self
    }

    pub fn build(self) -> CorsPolicy {
        self.policy
    }

    /// Builds the policy, rejecting insecure combinations (see [`CorsPolicy::validate`]).
    pub fn try_build(self) -> Result<CorsPolicy, InvalidCorsPolicy> {
        self.policy.validate()?;
        Ok(self.policy)
    }
}

#[derive(Clone, Default)]
pub struct CorsOptions {
    default_policy: Option<CorsPolicy>,
    policies: HashMap<String, CorsPolicy>,
}

impl CorsOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_default_policy<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut CorsPolicyBuilder),
    {
        let mut builder = CorsPolicyBuilder::new();
        configure(&mut builder);
        self.default_policy = Some(builder.build());
        self
    }

    pub fn add_policy<F>(&mut self, name: impl Into<String>, configure: F) -> &mut Self
    where
        F: FnOnce(&mut CorsPolicyBuilder),
    {
        let mut builder = CorsPolicyBuilder::new();
        configure(&mut builder);
        self.policies.insert(name.into(), builder.build());
        self
    }

    /// Validates every registered policy. Called by `WebApplicationBuilder::try_build`, so an
    /// insecure policy fails application startup instead of being served.
    pub fn validate(&self) -> Result<(), InvalidCorsPolicy> {
        if let Some(policy) = &self.default_policy {
            policy.validate()?;
        }
        for (name, policy) in &self.policies {
            policy.validate().map_err(|InvalidCorsPolicy(reason)| {
                InvalidCorsPolicy(format!("policy '{name}': {reason}"))
            })?;
        }
        Ok(())
    }

    pub fn get_policy(&self, name: Option<&str>) -> Option<&CorsPolicy> {
        match name {
            Some(name) => self.policies.get(name),
            None => self.default_policy.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CorsEndpointMetadata {
    Enabled(Option<String>),
    Disabled,
}

pub(crate) fn cors_middleware(policy_name: Option<String>, options: CorsOptions) -> Middleware {
    boxed_middleware(move |context: RequestContext, next: Next| {
        let mut effective_policy_name = policy_name.clone();
        let options = options.clone();

        async move {
            let Some(origin) = context.header(header::ORIGIN).map(str::to_string) else {
                return next.run(context).await;
            };

            if let Some(meta) = context
                .endpoint_metadata()
                .and_then(|meta| meta.get_typed_metadata::<CorsEndpointMetadata>())
            {
                match meta {
                    CorsEndpointMetadata::Disabled => return next.run(context).await,
                    CorsEndpointMetadata::Enabled(Some(name)) => {
                        effective_policy_name = Some(name.clone());
                    }
                    CorsEndpointMetadata::Enabled(None) => {}
                }
            }

            let Some(policy) = options
                .get_policy(effective_policy_name.as_deref())
                .cloned()
            else {
                return next.run(context).await;
            };

            let is_preflight = context.method() == Method::OPTIONS
                && context.header("access-control-request-method").is_some();

            if !is_origin_allowed(&origin, &policy) {
                if is_preflight {
                    return Ok(Results::no_content());
                }
                return next.run(context).await;
            }

            if is_preflight {
                let mut response = Results::no_content();
                apply_allow_origin(&mut response, &origin, &policy);

                let allow_methods = if policy.allow_any_method {
                    context
                        .header("access-control-request-method")
                        .map(str::to_ascii_uppercase)
                        .unwrap_or_else(|| "GET, POST, PUT, DELETE, OPTIONS, PATCH".to_string())
                } else if !policy.methods.is_empty() {
                    policy.methods.join(", ")
                } else {
                    "GET, POST, PUT, DELETE, OPTIONS, PATCH".to_string()
                };
                set_header(
                    &mut response,
                    header::ACCESS_CONTROL_ALLOW_METHODS,
                    &allow_methods,
                );

                if policy.allow_any_header {
                    let allow_headers = context
                        .header("access-control-request-headers")
                        .unwrap_or("*");
                    set_header(
                        &mut response,
                        header::ACCESS_CONTROL_ALLOW_HEADERS,
                        allow_headers,
                    );
                } else if !policy.headers.is_empty() {
                    set_header(
                        &mut response,
                        header::ACCESS_CONTROL_ALLOW_HEADERS,
                        &policy.headers.join(", "),
                    );
                }

                if let Some(max_age) = policy.preflight_max_age_seconds
                    && max_age > 0
                {
                    set_header(
                        &mut response,
                        header::ACCESS_CONTROL_MAX_AGE,
                        &max_age.to_string(),
                    );
                }

                return Ok(response);
            }

            context.on_starting(move |response| {
                apply_allow_origin(response, &origin, &policy);
                if !policy.exposed_headers.is_empty() {
                    set_header(
                        response,
                        header::ACCESS_CONTROL_EXPOSE_HEADERS,
                        &policy.exposed_headers.join(", "),
                    );
                }
            });

            next.run(context).await
        }
    })
}

fn is_origin_allowed(origin: &str, policy: &CorsPolicy) -> bool {
    if policy.allow_any_origin {
        return true;
    }
    if policy.origins.iter().any(|allowed| allowed == origin) {
        return true;
    }
    if let Some(predicate) = &policy.origin_predicate
        && predicate(origin)
    {
        return true;
    }
    false
}

fn apply_allow_origin(response: &mut WebResponse, origin: &str, policy: &CorsPolicy) {
    // Defense in depth: never pair a wildcard origin policy with credentials, even if
    // validation was bypassed.
    if policy.allow_credentials && !policy.allow_any_origin {
        set_header(response, header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        set_header(response, header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true");
        append_vary_origin(response);
    } else if policy.allow_any_origin {
        set_header(response, header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    } else {
        set_header(response, header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        append_vary_origin(response);
    }
}

fn append_vary_origin(response: &mut WebResponse) {
    let already_has_origin = response
        .headers()
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("origin"))
        });

    if !already_has_origin && let Ok(value) = HeaderValue::from_str("Origin") {
        response.headers_mut().append(header::VARY, value);
    }
}

fn set_header(response: &mut WebResponse, name: header::HeaderName, value: &str) {
    if let Ok(header_value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, header_value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_allow_origin_never_pairs_wildcard_with_credentials() {
        let mut builder = CorsPolicy::builder();
        builder.allow_any_origin().allow_credentials();
        let policy = builder.build();

        let mut response = Results::no_content();
        apply_allow_origin(&mut response, "https://evil.example", &policy);

        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(
            !response
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
        );
    }
}

use std::time::{SystemTime, UNIX_EPOCH};

use http::header::AUTHORIZATION;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rustnx_web::RequestContext;
use serde_json::{Map, Value};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::scheme::{AuthFuture, AuthenticationHandler, AuthenticationResult};

/// Default scheme name for JWT Bearer authentication.
pub const JWT_BEARER_SCHEME: &str = "Bearer";

/// Configuration for [`JwtBearerHandler`].
#[derive(Clone)]
pub struct JwtBearerOptions {
    pub scheme_name: String,
    pub decoding_key: DecodingKey,
    pub algorithm: Algorithm,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub validate_exp: bool,
    pub leeway_secs: u64,
    pub role_claim: String,
}

impl JwtBearerOptions {
    /// Creates options validating HS256 tokens signed with `secret`.
    pub fn with_hs256_secret(secret: impl AsRef<[u8]>) -> Self {
        Self {
            scheme_name: JWT_BEARER_SCHEME.to_string(),
            decoding_key: DecodingKey::from_secret(secret.as_ref()),
            algorithm: Algorithm::HS256,
            issuer: None,
            audience: None,
            validate_exp: true,
            leeway_secs: 0,
            role_claim: "role".to_string(),
        }
    }

    pub fn with_issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = Some(issuer.into());
        self
    }

    pub fn with_audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    pub fn with_algorithm(mut self, algorithm: Algorithm, decoding_key: DecodingKey) -> Self {
        self.algorithm = algorithm;
        self.decoding_key = decoding_key;
        self
    }
}

/// Helper for issuing HS256 JWT tokens (useful for auth services and integration tests).
pub fn issue_hs256_token(
    secret: impl AsRef<[u8]>,
    mut claims: Map<String, Value>,
    ttl_secs: u64,
) -> Result<String, jsonwebtoken::errors::Error> {
    if !claims.contains_key("exp") {
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + ttl_secs;
        claims.insert("exp".to_string(), Value::from(exp));
    }
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_ref()),
    )
}

/// Validates `Authorization: Bearer <token>` headers as JWTs.
pub struct JwtBearerHandler {
    options: JwtBearerOptions,
}

impl JwtBearerHandler {
    pub fn new(options: JwtBearerOptions) -> Self {
        Self { options }
    }
}

impl AuthenticationHandler for JwtBearerHandler {
    fn name(&self) -> &str {
        &self.options.scheme_name
    }

    fn authenticate(&self, context: &RequestContext) -> AuthFuture<'_> {
        let auth_header = context
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        Box::pin(async move {
            let Some(raw) = auth_header else {
                return AuthenticationResult::NoResult;
            };

            let Some(token) = raw
                .strip_prefix("Bearer ")
                .or_else(|| raw.strip_prefix("bearer "))
            else {
                return AuthenticationResult::NoResult;
            };

            let mut validation = Validation::new(self.options.algorithm);
            validation.validate_exp = self.options.validate_exp;
            validation.leeway = self.options.leeway_secs;
            if let Some(iss) = &self.options.issuer {
                validation.set_issuer(&[iss]);
            }
            if let Some(aud) = &self.options.audience {
                validation.set_audience(&[aud]);
            }

            let decoded = match decode::<Map<String, Value>>(
                token.trim(),
                &self.options.decoding_key,
                &validation,
            ) {
                Ok(data) => data,
                Err(err) => return AuthenticationResult::Fail(err.to_string()),
            };

            let mut claims = Vec::new();
            for (key, value) in decoded.claims {
                match value {
                    Value::String(s) => claims.push(Claim::new(key, s)),
                    Value::Number(n) => claims.push(Claim::new(key, n.to_string())),
                    Value::Bool(b) => claims.push(Claim::new(key, b.to_string())),
                    Value::Array(items)
                        if key == self.options.role_claim || key == "roles" || key == "role" =>
                    {
                        for item in items {
                            if let Some(s) = item.as_str() {
                                claims.push(Claim::new("role", s));
                            }
                        }
                    }
                    _ => {}
                }
            }

            AuthenticationResult::Success(ClaimsPrincipal::authenticated(
                &self.options.scheme_name,
                claims,
            ))
        })
    }
}

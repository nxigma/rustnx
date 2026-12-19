use std::time::{SystemTime, UNIX_EPOCH};

use http::header::AUTHORIZATION;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rustnx_web::RequestContext;
use serde_json::{Map, Value};

use crate::claims::{Claim, ClaimsPrincipal};
use crate::scheme::{AuthFuture, AuthenticationHandler, AuthenticationResult};

/// Default scheme name for JWT Bearer authentication.
pub const JWT_BEARER_SCHEME: &str = "Bearer";

/// Minimum recommended HMAC-SHA256 secret length (256 bits per RFC 7518 Section 3.2).
pub const MIN_HS256_SECRET_BYTES: usize = 32;

/// Configuration for [`JwtBearerHandler`].
#[derive(Clone)]
#[non_exhaustive]
pub struct JwtBearerOptions {
    pub scheme_name: String,
    pub decoding_key: DecodingKey,
    pub algorithm: Algorithm,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub validate_exp: bool,
    pub validate_nbf: bool,
    pub leeway_secs: u64,
    pub role_claim: String,
}

impl JwtBearerOptions {
    /// Creates options validating tokens with `decoding_key` and `algorithm`, for keys other
    /// than an HS256 secret (for example RS256 or ES256 public keys).
    pub fn new(decoding_key: DecodingKey, algorithm: Algorithm) -> Self {
        Self {
            scheme_name: JWT_BEARER_SCHEME.to_string(),
            decoding_key,
            algorithm,
            issuer: None,
            audience: None,
            validate_exp: true,
            validate_nbf: true,
            leeway_secs: 0,
            role_claim: "role".to_string(),
        }
    }

    /// Creates options validating HS256 tokens signed with `secret` (at least
    /// [`MIN_HS256_SECRET_BYTES`] bytes).
    ///
    /// Panics if `secret` is shorter than [`MIN_HS256_SECRET_BYTES`]; use
    /// [`Self::try_with_hs256_secret`] for fallible construction.
    pub fn with_hs256_secret(secret: impl AsRef<[u8]>) -> Self {
        Self::try_with_hs256_secret(secret)
            .expect("HS256 signing secret must be at least 32 bytes (256 bits)")
    }

    /// Creates options validating HS256 tokens signed with `secret`, returning an error if
    /// `secret` is shorter than [`MIN_HS256_SECRET_BYTES`].
    pub fn try_with_hs256_secret(secret: impl AsRef<[u8]>) -> Result<Self, &'static str> {
        let secret = secret.as_ref();
        if secret.len() < MIN_HS256_SECRET_BYTES {
            return Err("HS256 signing secret must be at least 32 bytes (256 bits)");
        }
        Ok(Self::new(
            DecodingKey::from_secret(secret),
            Algorithm::HS256,
        ))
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

            let Some((scheme, token)) = raw.trim().split_once(char::is_whitespace) else {
                return AuthenticationResult::NoResult;
            };
            if !scheme.eq_ignore_ascii_case(&self.options.scheme_name) {
                return AuthenticationResult::NoResult;
            }
            let token = token.trim();
            if token.is_empty() {
                return AuthenticationResult::NoResult;
            }

            let mut validation = Validation::new(self.options.algorithm);
            validation.validate_exp = self.options.validate_exp;
            validation.validate_nbf = self.options.validate_nbf;
            validation.leeway = self.options.leeway_secs;
            if let Some(iss) = &self.options.issuer {
                validation.set_issuer(&[iss]);
            }
            if let Some(aud) = &self.options.audience {
                validation.set_audience(&[aud]);
            }

            let decoded = match decode::<Map<String, Value>>(
                token,
                &self.options.decoding_key,
                &validation,
            ) {
                Ok(data) => data,
                Err(err) => return AuthenticationResult::fail(err.to_string()),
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

            AuthenticationResult::success_for(
                ClaimsPrincipal::authenticated(&self.options.scheme_name, claims),
                &self.options.scheme_name,
            )
        })
    }
}

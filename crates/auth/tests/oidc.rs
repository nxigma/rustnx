//! OpenID Connect sign-in and sign-out against a fake identity provider. The provider's token
//! endpoint enforces single-use codes, the client secret, the redirect URI, and PKCE.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{Response, StatusCode};
use jsonwebtoken::jwk::Jwk;
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use rustnx_auth::{
    AuthContextExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
    AuthenticationContextExt, AuthenticationProperties, Claim, ClientAssertionKey,
    ClientAuthenticationMethod, OpenIdConnectOptions, OpenIdConnectResponseMode,
};
use rustnx_http::{BoxHttpFuture, HttpClient, HttpRequest, Transport};
use rustnx_web::{DataProtectionServiceCollectionExt, RequestContext, Results, WebApplication};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::{Browser, Reply, TestClock, TestKey, form_encode, now_secs, parse_query, query_param};

const ISSUER: &str = "https://id.test";
const CORRELATION: &str = ".RustNX.Correlation.OpenIdConnect.";
const AUTH_COOKIE: &str = ".RustNX.Cookies";

struct Grant {
    client_id: String,
    redirect_uri: String,
    nonce: String,
    code_challenge: Option<String>,
    sub: String,
}

type Tweak = Box<dyn Fn(&mut Value) + Send>;

#[derive(Default)]
struct IdpState {
    grants: HashMap<String, Grant>,
    next_code: usize,
    /// Changes the next ID tokens' claims.
    tweak: Option<Tweak>,
    userinfo_sub: Option<String>,
    token_requests: Vec<Vec<(String, String)>>,
    /// How the client authenticated at the token endpoint, per request.
    client_auth: Vec<&'static str>,
    /// Advertised in discovery as `token_endpoint_auth_methods_supported`.
    auth_methods: Option<Vec<&'static str>>,
    /// Signs ID tokens with HS256 and this secret instead of the ES256 key.
    hs256_secret: Option<String>,
    /// The client has no secret (public client): none may be sent.
    public_client: bool,
    /// The registered client secret, when not the default `s3cret`.
    client_secret: Option<String>,
    /// The client's registered public key (JWK) for `private_key_jwt`.
    client_jwk: Option<Value>,
    /// `jti` values of accepted client assertions (replays are refused).
    seen_jti: Vec<String>,
}

#[derive(Clone)]
struct FakeIdp {
    state: Arc<Mutex<IdpState>>,
    key: Arc<TestKey>,
}

impl FakeIdp {
    fn new() -> Self {
        Self {
            state: Arc::default(),
            key: Arc::new(TestKey::es256("idp-1")),
        }
    }

    /// The user `sub` approves the authorization request at `authorize_url`.
    fn approve(&self, authorize_url: &str, sub: &str) -> String {
        let param = |name: &str| query_param(authorize_url, name);
        let mut state = self.state.lock().unwrap();
        state.next_code += 1;
        let code = format!("code-{}", state.next_code);
        state.grants.insert(
            code.clone(),
            Grant {
                client_id: param("client_id").unwrap(),
                redirect_uri: param("redirect_uri").unwrap(),
                nonce: param("nonce").unwrap(),
                code_challenge: param("code_challenge"),
                sub: sub.to_string(),
            },
        );
        code
    }

    fn token(&self, form: &[(String, String)], authorization: Option<&str>) -> (u16, Value) {
        let field = |name: &str| form.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let invalid_client = |description: &str| {
            (
                401,
                json!({ "error": "invalid_client", "error_description": description }),
            )
        };
        let invalid = |description: &str| {
            (
                400,
                json!({ "error": "invalid_grant", "error_description": description }),
            )
        };
        let mut state = self.state.lock().unwrap();
        state.token_requests.push(form.to_vec());
        // RFC 6749 §2.3.1: Basic credentials are form-encoded before Base64.
        let basic = authorization
            .and_then(|value| value.strip_prefix("Basic "))
            .map(|b64| {
                let decoded = String::from_utf8(STANDARD.decode(b64).unwrap()).unwrap();
                let (id, secret) = decoded.split_once(':').unwrap();
                let decoded = parse_query(&format!("id={id}&secret={secret}"));
                (decoded[0].1.clone(), decoded[1].1.clone())
            });
        let expected_secret = (!state.public_client).then(|| {
            state
                .client_secret
                .clone()
                .unwrap_or_else(|| "s3cret".to_string())
        });
        let (client_id, secret, method) = match (&basic, field("client_assertion")) {
            (Some((id, secret)), _) => (Some(id.clone()), Some(secret.clone()), "basic"),
            (None, Some(assertion)) => {
                // RFC 7523 §3: verify the assertion as the provider would.
                if field("client_assertion_type").as_deref()
                    != Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
                    || field("client_secret").is_some()
                {
                    return invalid_client("bad client assertion request");
                }
                let header = decode_header(&assertion).unwrap();
                let (key, method) = if header.alg == Algorithm::HS256 {
                    let secret = expected_secret.clone().unwrap_or_default();
                    (
                        DecodingKey::from_secret(secret.as_bytes()),
                        "client_secret_jwt",
                    )
                } else {
                    let Some(jwk) = &state.client_jwk else {
                        return invalid_client("no registered client key");
                    };
                    let jwk: Jwk = serde_json::from_value(jwk.clone()).unwrap();
                    assert_eq!(header.kid.as_deref(), jwk.common.key_id.as_deref());
                    (DecodingKey::from_jwk(&jwk).unwrap(), "private_key_jwt")
                };
                let mut validation = Validation::new(header.alg);
                validation.set_audience(&[format!("{ISSUER}/token")]);
                validation.set_issuer(&["app"]);
                validation.sub = Some("app".to_string());
                validation.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
                let Ok(data) = decode::<Value>(&assertion, &key, &validation) else {
                    return invalid_client("client assertion verification failed");
                };
                let jti = data.claims["jti"].as_str().unwrap_or_default().to_string();
                if jti.is_empty() || state.seen_jti.contains(&jti) {
                    return invalid_client("client assertion replayed");
                }
                state.seen_jti.push(jti);
                (field("client_id"), expected_secret.clone(), method)
            }
            (None, None) if field("client_secret").is_some() => {
                (field("client_id"), field("client_secret"), "post")
            }
            (None, None) => (field("client_id"), None, "none"),
        };
        state.client_auth.push(method);
        let Some(grant) = field("code").and_then(|code| state.grants.remove(&code)) else {
            return invalid("unknown or used code");
        };
        if field("grant_type").as_deref() != Some("authorization_code")
            || client_id != Some(grant.client_id.clone())
            || secret != expected_secret
            || field("redirect_uri") != Some(grant.redirect_uri.clone())
        {
            return invalid("client or redirect_uri mismatch");
        }
        if let Some(challenge) = &grant.code_challenge {
            let verifier = field("code_verifier").unwrap_or_default();
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != *challenge {
                return invalid("PKCE verification failed");
            }
        }
        let mut claims = json!({
            "iss": ISSUER, "aud": "app", "sub": grant.sub, "nonce": grant.nonce,
            "iat": now_secs(), "exp": now_secs() + 3600,
            "email": format!("{}@example.com", grant.sub), "amr": ["pwd", "mfa"],
        });
        if let Some(tweak) = &state.tweak {
            tweak(&mut claims);
        }
        (
            200,
            json!({
                "id_token": match &state.hs256_secret {
                    Some(secret) => encode(
                        &Header::new(Algorithm::HS256),
                        &claims,
                        &EncodingKey::from_secret(secret.as_bytes()),
                    )
                    .unwrap(),
                    None => self.key.sign(&claims),
                },
                "access_token": format!("at-{}", grant.sub),
                "refresh_token": "rt-1",
                "token_type": "Bearer",
                "expires_in": 3600,
            }),
        )
    }
}

impl Transport for FakeIdp {
    fn send(&self, request: HttpRequest) -> BoxHttpFuture {
        let idp = self.clone();
        Box::pin(async move {
            let (status, body) = match request.uri().path() {
                "/.well-known/openid-configuration" => {
                    let methods = idp.state.lock().unwrap().auth_methods.clone();
                    let mut document = json!({
                        "issuer": ISSUER,
                        "jwks_uri": format!("{ISSUER}/jwks"),
                        "authorization_endpoint": format!("{ISSUER}/authorize"),
                        "token_endpoint": format!("{ISSUER}/token"),
                        "userinfo_endpoint": format!("{ISSUER}/userinfo"),
                        "end_session_endpoint": format!("{ISSUER}/logout"),
                    });
                    if let Some(methods) = methods {
                        document["token_endpoint_auth_methods_supported"] = json!(methods);
                    }
                    (200, document)
                }
                "/jwks" => (200, json!({ "keys": [idp.key.jwk] })),
                "/token" => {
                    assert_eq!(
                        request.headers()[CONTENT_TYPE],
                        "application/x-www-form-urlencoded"
                    );
                    let form = parse_query(std::str::from_utf8(request.body()).unwrap());
                    let authorization = request
                        .headers()
                        .get(AUTHORIZATION)
                        .map(|v| v.to_str().unwrap().to_string());
                    idp.token(&form, authorization.as_deref())
                }
                "/userinfo" => {
                    let bearer = request.headers()[AUTHORIZATION].to_str().unwrap();
                    let sub = bearer.strip_prefix("Bearer at-").unwrap().to_string();
                    let sub = idp
                        .state
                        .lock()
                        .unwrap()
                        .userinfo_sub
                        .clone()
                        .unwrap_or(sub);
                    (
                        200,
                        json!({ "sub": sub, "given_name": "Alice", "email_verified": true }),
                    )
                }
                _ => (404, json!({})),
            };
            Ok(Response::builder()
                .status(status)
                .body(Bytes::from(body.to_string()))
                .unwrap())
        })
    }
}

fn app(idp: &FakeIdp, configure: impl FnOnce(&mut OpenIdConnectOptions)) -> WebApplication {
    let mut builder = WebApplication::builder();
    builder.services().add_data_protection(|_| {}).unwrap();
    builder.services().add_instance(
        HttpClient::builder()
            .transport(Arc::new(idp.clone()))
            .build(),
    );
    let clock = TestClock::new();
    builder
        .services()
        .add_authentication()
        .add_cookie_authentication(|_| {})
        .add_openid_connect(|o| {
            o.with_authority(ISSUER)
                .with_client_id("app")
                .with_client_secret("s3cret")
                .with_save_tokens(true)
                .with_clock(move || clock.now());
            configure(o);
        })
        .set_default_scheme("Cookies")
        .set_default_challenge_scheme("OpenIdConnect");
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    app.map_get("/secret", |ctx: RequestContext| async move {
        let user = ctx.user();
        let value = |t: &str| user.find_first(t).unwrap_or("-").to_string();
        let amr: Vec<_> = user
            .claims
            .iter()
            .filter(|c| c.claim_type == "amr")
            .map(|c| c.value.as_str())
            .collect();
        Results::text(
            StatusCode::OK,
            format!(
                "{} {} given_name={} nonce={} aud={} amr={}",
                value("sub"),
                value("email"),
                value("given_name"),
                value("nonce"),
                value("aud"),
                amr.join(",")
            ),
        )
    })
    .unwrap()
    .require_authorization();
    app.map_get("/tokens", |ctx: RequestContext| async move {
        let mut out = Vec::new();
        for name in ["access_token", "refresh_token", "token_type", "expires_at"] {
            out.push(format!(
                "{name}={}",
                ctx.get_token(name).await.unwrap().unwrap_or_default()
            ));
        }
        let id_token = ctx.get_token("id_token").await.unwrap();
        out.push(format!("id_token={}", id_token.is_some()));
        Results::text(StatusCode::OK, out.join(" "))
    })
    .unwrap()
    .require_authorization();
    app.map_post("/logout", |ctx: RequestContext| async move {
        let properties = match ctx.query() {
            Some(q) => AuthenticationProperties::new()
                .with_redirect_uri(q.strip_prefix("returnUrl=").unwrap_or("/")),
            None => AuthenticationProperties::new(),
        };
        ctx.sign_out_with_scheme("Cookies", &properties).await?;
        ctx.sign_out_with_scheme("OpenIdConnect", &properties).await
    })
    .unwrap();
    app
}

/// Starts sign-in at `path` and returns the authorization URL the browser is sent to.
async fn challenge(app: &WebApplication, browser: &mut Browser, path: &str) -> String {
    let reply = browser.get(app, path).await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    reply.location.unwrap()
}

async fn callback(
    app: &WebApplication,
    browser: &mut Browser,
    authorize: &str,
    code: &str,
) -> Reply {
    let state = query_param(authorize, "state").unwrap();
    browser
        .get(
            app,
            &format!(
                "/signin-oidc?code={}&state={}",
                form_encode(code),
                form_encode(&state)
            ),
        )
        .await
}

async fn sign_in(app: &WebApplication, idp: &FakeIdp, browser: &mut Browser, path: &str) -> Reply {
    let authorize = challenge(app, browser, path).await;
    let code = idp.approve(&authorize, "alice");
    callback(app, browser, &authorize, &code).await
}

#[tokio::test]
async fn signs_in_with_the_authorization_code_flow() {
    let idp = FakeIdp::new();
    let app = app(&idp, |_| {});
    let mut browser = Browser::default();

    let challenge_reply = browser.get(&app, "/secret?tab=1").await;
    assert_eq!(challenge_reply.status, StatusCode::FOUND);
    let authorize = challenge_reply.location.clone().unwrap();
    assert!(
        authorize.starts_with(&format!("{ISSUER}/authorize?")),
        "{authorize}"
    );
    let param = |name: &str| query_param(&authorize, name);
    assert_eq!(param("client_id").as_deref(), Some("app"));
    assert_eq!(param("response_type").as_deref(), Some("code"));
    assert_eq!(param("scope").as_deref(), Some("openid profile"));
    assert_eq!(
        param("redirect_uri").as_deref(),
        Some("http://app.test/signin-oidc")
    );
    assert_eq!(param("code_challenge_method").as_deref(), Some("S256"));
    assert_eq!(param("code_challenge").unwrap().len(), 43);
    assert!(param("nonce").unwrap().len() >= 43);
    assert!(param("response_mode").is_none());
    let correlation = challenge_reply
        .set_cookies
        .iter()
        .find(|c| c.starts_with(CORRELATION))
        .expect("correlation cookie");
    assert!(correlation.contains("Path=/signin-oidc"), "{correlation}");
    assert!(correlation.contains("HttpOnly") && correlation.contains("SameSite=Lax"));

    let code = idp.approve(&authorize, "alice");
    let reply = callback(&app, &mut browser, &authorize, &code).await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(reply.location.as_deref(), Some("/secret?tab=1"));
    assert!(browser.cookie(AUTH_COOKIE).is_some());
    assert!(!browser.has_cookie_starting_with(CORRELATION));

    // Protocol claims (nonce, aud, ...) are dropped; arrays become one claim per value.
    let reply = browser.get(&app, "/secret").await;
    assert_eq!(
        reply.body,
        "alice alice@example.com given_name=- nonce=- aud=- amr=pwd,mfa"
    );
    let reply = browser.get(&app, "/tokens").await;
    assert_eq!(
        reply.body,
        "access_token=at-alice refresh_token=rt-1 token_type=Bearer \
         expires_at=2027-01-15T09:00:00Z id_token=true"
    );

    // The token request carried the secret and the PKCE verifier.
    let sent_verifier = idp.state.lock().unwrap().token_requests[0]
        .iter()
        .any(|(name, _)| name == "code_verifier");
    assert!(sent_verifier);

    // Replaying the callback fails: the correlation cookie is gone and the code is used.
    let replay = callback(&app, &mut browser, &authorize, &code).await;
    assert_eq!(replay.status, StatusCode::BAD_REQUEST);
    assert_eq!(replay.detail().as_deref(), Some("Correlation failed."));
}

#[tokio::test]
async fn rejects_forged_or_mismatched_callbacks() {
    let idp = FakeIdp::new();
    let app = app(&idp, |_| {});

    // Tampered state.
    let mut browser = Browser::default();
    let authorize = challenge(&app, &mut browser, "/secret").await;
    let state = query_param(&authorize, "state").unwrap();
    // Change a character in the middle (every bit there is data; the last base64url character
    // may carry unused bits) to a different one.
    let mut forged = state.clone().into_bytes();
    let mid = forged.len() / 2;
    forged[mid] = if forged[mid] == b'A' { b'B' } else { b'A' };
    let forged = String::from_utf8(forged).unwrap();
    let reply = browser
        .get(&app, &format!("/signin-oidc?code=x&state={forged}"))
        .await;
    assert_eq!(reply.detail().as_deref(), Some("The state is invalid."));

    // Login CSRF: an attacker's state and code delivered to a victim browser, which has no
    // matching correlation cookie.
    let mut attacker = Browser::default();
    let authorize = challenge(&app, &mut attacker, "/secret").await;
    let code = idp.approve(&authorize, "mallory");
    let mut victim = Browser::default();
    let reply = callback(&app, &mut victim, &authorize, &code).await;
    assert_eq!(reply.detail().as_deref(), Some("Correlation failed."));
    assert!(victim.cookie(AUTH_COOKIE).is_none());

    // Missing state.
    let reply = victim.get(&app, "/signin-oidc?code=x").await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("The state parameter is missing.")
    );

    let cases: Vec<(Tweak, &str)> = vec![
        (
            Box::new(|c| c["nonce"] = json!("replayed")),
            "The nonce is invalid.",
        ),
        (
            Box::new(|c| c["aud"] = json!("other-app")),
            "The ID token is invalid: The audience is invalid.",
        ),
        (
            Box::new(|c| c["iss"] = json!("https://evil.test")),
            "The ID token is invalid: The issuer is invalid.",
        ),
        (
            Box::new(|c| c["exp"] = json!(now_secs() - 600)),
            "The ID token is invalid: The token expired.",
        ),
        (
            Box::new(|c| {
                c["aud"] = json!(["app", "other"]);
                c["azp"] = json!("other");
            }),
            "The ID token's azp is invalid.",
        ),
    ];
    for (tweak, expected) in cases {
        idp.state.lock().unwrap().tweak = Some(tweak);
        let mut browser = Browser::default();
        let reply = sign_in(&app, &idp, &mut browser, "/secret").await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{expected}");
        assert_eq!(reply.detail().as_deref(), Some(expected));
        assert!(browser.cookie(AUTH_COOKIE).is_none());
    }
    idp.state.lock().unwrap().tweak = None;

    // A code issued for another PKCE challenge (stolen code) is refused by the provider.
    let mut browser = Browser::default();
    let authorize = challenge(&app, &mut browser, "/secret").await;
    let other = challenge(&app, &mut Browser::default(), "/secret").await;
    let mut stolen = authorize.clone();
    let theirs = query_param(&other, "code_challenge").unwrap();
    let mine = query_param(&authorize, "code_challenge").unwrap();
    stolen = stolen.replace(&mine, &theirs);
    let code = idp.approve(&stolen, "alice");
    let reply = callback(&app, &mut browser, &authorize, &code).await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("the token endpoint rejected the code (invalid_grant: PKCE verification failed)")
    );
}

#[tokio::test]
async fn access_denied_and_remote_failure_handling() {
    let idp = FakeIdp::new();

    // Without access_denied_path the provider's error is a remote failure.
    let app_plain = app(&idp, |_| {});
    let mut browser = Browser::default();
    let authorize = challenge(&app_plain, &mut browser, "/secret").await;
    let state = query_param(&authorize, "state").unwrap();
    let reply = browser
        .get(
            &app_plain,
            &format!(
                "/signin-oidc?error=access_denied&error_description=User%20declined&state={}",
                form_encode(&state)
            ),
        )
        .await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("access_denied: User declined")
    );

    // With access_denied_path, the user is sent there with the return URL.
    let app_denied = app(&idp, |o| {
        o.with_access_denied_path("/denied");
    });
    let mut browser = Browser::default();
    let authorize = challenge(&app_denied, &mut browser, "/secret?x=1").await;
    let state = query_param(&authorize, "state").unwrap();
    let reply = browser
        .get(
            &app_denied,
            &format!(
                "/signin-oidc?error=access_denied&state={}",
                form_encode(&state)
            ),
        )
        .await;
    assert_eq!(
        reply.location.as_deref(),
        Some("/denied?ReturnUrl=%2Fsecret%3Fx%3D1")
    );

    // on_remote_failure can answer with its own page.
    let app_event = app(&idp, |o| {
        o.events.on_remote_failure(|mut ctx| async move {
            let target = format!(
                "/login-error?from={}",
                ctx.properties
                    .as_ref()
                    .and_then(|p| p.redirect_uri.clone())
                    .unwrap_or_default()
            );
            let mut response = Results::status(StatusCode::FOUND);
            response
                .headers_mut()
                .insert(http::header::LOCATION, target.parse().unwrap());
            ctx.handle_response(response);
            ctx
        });
    });
    let mut browser = Browser::default();
    let authorize = challenge(&app_event, &mut browser, "/secret").await;
    let state = query_param(&authorize, "state").unwrap();
    let reply = browser
        .get(
            &app_event,
            &format!(
                "/signin-oidc?error=server_error&state={}",
                form_encode(&state)
            ),
        )
        .await;
    assert_eq!(reply.location.as_deref(), Some("/login-error?from=/secret"));
}

#[tokio::test]
async fn form_post_userinfo_and_events() {
    let idp = FakeIdp::new();
    let app = app(&idp, |o| {
        o.with_response_mode(OpenIdConnectResponseMode::FormPost)
            .with_scope("email")
            .with_user_info(true);
        o.events
            .on_redirect_to_identity_provider(|mut ctx| async move {
                ctx.set_parameter("prompt", "login");
                ctx
            })
            .on_token_validated(|mut ctx| async move {
                if ctx.principal.find_first("sub") == Some("banned") {
                    ctx.fail("This account is suspended.");
                }
                ctx.principal.claims.push(Claim::new("tenant", "acme"));
                ctx
            });
    });

    let mut browser = Browser::default();
    let challenge_reply = browser.get(&app, "/secret").await;
    let authorize = challenge_reply.location.clone().unwrap();
    assert_eq!(
        query_param(&authorize, "response_mode").as_deref(),
        Some("form_post")
    );
    assert_eq!(query_param(&authorize, "prompt").as_deref(), Some("login"));
    assert_eq!(
        query_param(&authorize, "scope").as_deref(),
        Some("openid profile email")
    );
    // form_post is a cross-site POST: the correlation cookie must be SameSite=None; Secure.
    let correlation = challenge_reply
        .set_cookies
        .iter()
        .find(|c| c.starts_with(CORRELATION))
        .unwrap();
    assert!(correlation.contains("SameSite=None") && correlation.contains("Secure"));

    let code = idp.approve(&authorize, "alice");
    let state = query_param(&authorize, "state").unwrap();
    let form = format!("code={}&state={}", form_encode(&code), form_encode(&state));
    let reply = browser
        .request(&app, "POST", "/signin-oidc", Some(&form))
        .await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    let reply = browser.get(&app, "/secret").await;
    // given_name came from the userinfo endpoint.
    assert!(
        reply
            .body
            .starts_with("alice alice@example.com given_name=Alice"),
        "{}",
        reply.body
    );

    // The token_validated event can refuse a user.
    let mut browser = Browser::default();
    let authorize = challenge(&app, &mut browser, "/secret").await;
    let code = idp.approve(&authorize, "banned");
    let state = query_param(&authorize, "state").unwrap();
    let form = format!("code={}&state={}", form_encode(&code), form_encode(&state));
    let reply = browser
        .request(&app, "POST", "/signin-oidc", Some(&form))
        .await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("This account is suspended.")
    );

    // A userinfo response for another subject is refused.
    idp.state.lock().unwrap().userinfo_sub = Some("someone-else".to_string());
    let mut browser = Browser::default();
    let authorize = challenge(&app, &mut browser, "/secret").await;
    let code = idp.approve(&authorize, "alice");
    let state = query_param(&authorize, "state").unwrap();
    let form = format!("code={}&state={}", form_encode(&code), form_encode(&state));
    let reply = browser
        .request(&app, "POST", "/signin-oidc", Some(&form))
        .await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("The userinfo sub does not match the ID token.")
    );
}

#[tokio::test]
async fn federated_sign_out() {
    let idp = FakeIdp::new();
    let app = app(&idp, |_| {});
    let mut browser = Browser::default();
    sign_in(&app, &idp, &mut browser, "/secret").await;
    assert!(browser.cookie(AUTH_COOKIE).is_some());

    let reply = browser
        .request(&app, "POST", "/logout?returnUrl=/bye", None)
        .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    let logout = reply.location.unwrap();
    assert!(logout.starts_with(&format!("{ISSUER}/logout?")), "{logout}");
    assert!(
        query_param(&logout, "id_token_hint")
            .unwrap()
            .split('.')
            .count()
            == 3
    );
    assert_eq!(query_param(&logout, "client_id").as_deref(), Some("app"));
    assert_eq!(
        query_param(&logout, "post_logout_redirect_uri").as_deref(),
        Some("http://app.test/signout-callback-oidc")
    );
    // The local session ended in the same response.
    assert!(browser.cookie(AUTH_COOKIE).is_none());

    // The provider redirects back; the browser continues to the requested page.
    let state = query_param(&logout, "state").unwrap();
    let reply = browser
        .get(
            &app,
            &format!("/signout-callback-oidc?state={}", form_encode(&state)),
        )
        .await;
    assert_eq!(reply.location.as_deref(), Some("/bye"));

    // An absolute return URL (open redirect) is never followed.
    let mut browser = Browser::default();
    sign_in(&app, &idp, &mut browser, "/secret").await;
    let reply = browser
        .request(&app, "POST", "/logout?returnUrl=https://evil.test/", None)
        .await;
    let state = query_param(&reply.location.unwrap(), "state").unwrap();
    let reply = browser
        .get(
            &app,
            &format!("/signout-callback-oidc?state={}", form_encode(&state)),
        )
        .await;
    assert_eq!(reply.location.as_deref(), Some("/"));

    // A forged state falls back to signed_out_redirect_uri.
    let reply = browser
        .get(&app, "/signout-callback-oidc?state=forged")
        .await;
    assert_eq!(reply.location.as_deref(), Some("/"));
}

#[tokio::test]
async fn client_secret_basic_and_post() {
    let idp = FakeIdp::new();
    let client_auth = || idp.state.lock().unwrap().client_auth.clone();

    // Auto with no advertised methods: client_secret_post.
    let app_auto = app(&idp, |_| {});
    sign_in(&app_auto, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(client_auth(), vec!["post"]);

    // Forced basic. A secret with reserved characters (':' would split it) is form-encoded
    // inside Basic, and the provider decodes it back.
    idp.state.lock().unwrap().client_secret = Some("p@ss:w rd/+".to_string());
    let app_basic = app(&idp, |o| {
        o.with_client_secret("p@ss:w rd/+")
            .with_client_authentication(ClientAuthenticationMethod::ClientSecretBasic);
    });
    let reply = sign_in(&app_basic, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(client_auth().last(), Some(&"basic"));
    // The secret is never also in the body.
    let body_has_secret = idp
        .state
        .lock()
        .unwrap()
        .token_requests
        .last()
        .unwrap()
        .iter()
        .any(|(n, _)| n == "client_secret");
    assert!(!body_has_secret);

    // Auto follows discovery when the provider only supports basic (a fresh app re-reads it).
    idp.state.lock().unwrap().client_secret = None;
    idp.state.lock().unwrap().auth_methods = Some(vec!["client_secret_basic", "private_key_jwt"]);
    let app_discovered = app(&idp, |_| {});
    let reply = sign_in(&app_discovered, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(client_auth().last(), Some(&"basic"));

    // ... and prefers post when both are listed.
    idp.state.lock().unwrap().auth_methods =
        Some(vec!["client_secret_basic", "client_secret_post"]);
    let app_both = app(&idp, |_| {});
    sign_in(&app_both, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(client_auth().last(), Some(&"post"));
}

#[tokio::test]
async fn jwt_client_authentication() {
    let idp = FakeIdp::new();
    let client_auth = || idp.state.lock().unwrap().client_auth.clone();
    let last_body = || {
        idp.state
            .lock()
            .unwrap()
            .token_requests
            .last()
            .unwrap()
            .clone()
    };

    // private_key_jwt: no shared secret at all; Auto picks it when a key is configured.
    let client_key = TestKey::es256("client-1");
    idp.state.lock().unwrap().client_jwk = Some(client_key.jwk.clone());
    let assertion_key = ClientAssertionKey::new(
        client_key.encoding.clone(),
        Algorithm::ES256,
        Some("client-1".to_string()),
    );
    let key = assertion_key.clone();
    let app_private = app(&idp, move |o| {
        o.client_secret = None;
        o.with_client_assertion_key(key);
    });
    for _ in 0..2 {
        // Each request carries a fresh jti; the provider refuses replays.
        let reply = sign_in(&app_private, &idp, &mut Browser::default(), "/secret").await;
        assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    }
    assert_eq!(client_auth(), vec!["private_key_jwt", "private_key_jwt"]);
    assert!(!last_body().iter().any(|(n, _)| n == "client_secret"));
    assert_eq!(idp.state.lock().unwrap().seen_jti.len(), 2);

    // A key the provider has not registered is refused (invalid_client).
    idp.state.lock().unwrap().client_jwk = Some(TestKey::es256("client-1").jwk);
    let reply = sign_in(&app_private, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(
        reply.detail().unwrap().contains("invalid_client"),
        "{:?}",
        reply.detail()
    );

    // client_secret_jwt: the secret signs the assertion and is never sent.
    let app_secret_jwt = app(&idp, |o| {
        o.with_client_authentication(ClientAuthenticationMethod::ClientSecretJwt);
    });
    let reply = sign_in(&app_secret_jwt, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(client_auth().last(), Some(&"client_secret_jwt"));
    assert!(
        !last_body()
            .iter()
            .any(|(n, v)| n == "client_secret" || v.contains("s3cret"))
    );

    // Signed with the wrong secret, the assertion fails.
    idp.state.lock().unwrap().client_secret = Some("rotated".to_string());
    let reply = sign_in(&app_secret_jwt, &idp, &mut Browser::default(), "/secret").await;
    assert!(reply.detail().unwrap().contains("invalid_client"));
}

#[tokio::test]
async fn hmac_id_tokens_use_the_client_secret() {
    let idp = FakeIdp::new();
    let app_confidential = app(&idp, |_| {});

    // An HS256 ID token keyed with the client secret is accepted.
    idp.state.lock().unwrap().hs256_secret = Some("s3cret".to_string());
    let mut browser = Browser::default();
    let reply = sign_in(&app_confidential, &idp, &mut browser, "/secret").await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert!(
        browser
            .get(&app_confidential, "/secret")
            .await
            .body
            .starts_with("alice ")
    );

    // Keyed with anything else, it is not.
    idp.state.lock().unwrap().hs256_secret = Some("another-secret".to_string());
    let reply = sign_in(&app_confidential, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("The ID token is invalid: The signature is invalid.")
    );

    // A public client has no secret, so it never accepts HMAC ID tokens.
    {
        let mut state = idp.state.lock().unwrap();
        state.public_client = true;
        state.hs256_secret = Some(String::new());
    }
    let app_public = app(&idp, |o| {
        o.client_secret = None;
    });
    let reply = sign_in(&app_public, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(
        reply.detail().as_deref(),
        Some("The ID token is invalid: The signing algorithm is not allowed.")
    );
    // The same public client accepts the provider's asymmetric tokens.
    idp.state.lock().unwrap().hs256_secret = None;
    let reply = sign_in(&app_public, &idp, &mut Browser::default(), "/secret").await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(idp.state.lock().unwrap().client_auth.last(), Some(&"none"));
}

#[test]
fn invalid_configurations_fail_the_build() {
    let build = |data_protection: bool, configure: fn(&mut OpenIdConnectOptions)| {
        let mut builder = WebApplication::builder();
        if data_protection {
            builder.services().add_data_protection(|_| {}).unwrap();
        }
        builder
            .services()
            .add_authentication()
            .add_cookie_authentication(|_| {})
            .add_openid_connect(configure);
        builder.try_build().err().map(|e| e.to_string())
    };
    let ok = |o: &mut OpenIdConnectOptions| {
        o.with_authority(ISSUER).with_client_id("app");
    };
    assert!(build(true, ok).is_none());
    assert!(build(false, ok).unwrap().contains("DataProtectionProvider"));
    assert!(
        build(true, |o| {
            o.with_authority(ISSUER);
        })
        .unwrap()
        .contains("client_id is required")
    );
    assert!(
        build(true, |o| {
            o.with_authority("http://id.test").with_client_id("app");
        })
        .unwrap()
        .contains("must use https")
    );
    assert!(
        build(true, |o| {
            o.with_authority(ISSUER)
                .with_client_id("app")
                .with_sign_in_scheme("OpenIdConnect");
        })
        .unwrap()
        .contains("not itself")
    );
    assert!(
        build(true, |o| {
            o.with_authority(ISSUER)
                .with_client_id("app")
                .with_client_authentication(ClientAuthenticationMethod::PrivateKeyJwt);
        })
        .unwrap()
        .contains("with_client_assertion_key")
    );
    assert!(
        build(true, |o| {
            o.with_authority(ISSUER)
                .with_client_id("app")
                .with_client_authentication(ClientAuthenticationMethod::ClientSecretJwt);
        })
        .unwrap()
        .contains("needs client_secret")
    );
    assert!(
        build(true, |o| {
            o.with_authority(ISSUER)
                .with_client_id("app")
                .with_client_assertion_key(ClientAssertionKey::new(
                    EncodingKey::from_secret(b"k"),
                    Algorithm::HS256,
                    None,
                ));
        })
        .unwrap()
        .contains("must be asymmetric")
    );
}

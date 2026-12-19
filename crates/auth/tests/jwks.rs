//! JWT bearer with OpenID Connect discovery and rotating JSON Web Key Sets, against a fake
//! identity provider served through `rustnx_http::Transport`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::header::{AUTHORIZATION, CACHE_CONTROL, ETAG, IF_NONE_MATCH, WWW_AUTHENTICATE};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair};
use rustnx_auth::{
    AuthContextExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
    AuthenticationContextExt, Claim, JwkSet, JwtBearerOptions, SigningConfiguration,
};
use rustnx_http::{BoxHttpFuture, HttpClient, HttpRequest, Transport};
use rustnx_web::{RequestContext, Results, WebApplication};
use serde_json::{Value, json};

const ISSUER: &str = "https://id.test";
const MINUTE: u64 = 60;

#[derive(Clone)]
struct TestClock(Arc<AtomicU64>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1_800_000_000)))
    }
    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
    fn advance(&self, secs: u64) {
        self.0.fetch_add(secs, Ordering::SeqCst);
    }
}

struct TestKey {
    kid: String,
    algorithm: Algorithm,
    encoding: EncodingKey,
    jwk: Value,
}

impl TestKey {
    fn es256(kid: &str) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = pair.public_key().as_ref();
        Self {
            kid: kid.to_string(),
            algorithm: Algorithm::ES256,
            encoding: EncodingKey::from_ec_der(pkcs8.as_ref()),
            jwk: json!({
                "kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": kid,
                "x": URL_SAFE_NO_PAD.encode(&public[1..33]),
                "y": URL_SAFE_NO_PAD.encode(&public[33..65]),
            }),
        }
    }

    fn ed25519(kid: &str) -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        Self {
            kid: kid.to_string(),
            algorithm: Algorithm::EdDSA,
            encoding: EncodingKey::from_ed_der(pkcs8.as_ref()),
            jwk: json!({
                "kty": "OKP", "crv": "Ed25519", "kid": kid,
                "x": URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
            }),
        }
    }

    fn sign(&self, claims: &Value) -> String {
        let mut header = Header::new(self.algorithm);
        header.kid = Some(self.kid.clone());
        encode(&header, claims, &self.encoding).unwrap()
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn claims(sub: &str) -> Value {
    json!({ "sub": sub, "iss": ISSUER, "aud": "api", "exp": now_secs() + 3600 })
}

#[derive(Default)]
struct IdpState {
    keys: Vec<Value>,
    fail: bool,
    slow: bool,
    etag: Option<String>,
    cache_control: Option<String>,
    /// (path, If-None-Match) of every request.
    log: Vec<(String, Option<String>)>,
}

/// A fake identity provider: a discovery document plus a key set.
#[derive(Clone, Default)]
struct FakeIdp(Arc<Mutex<IdpState>>);

impl FakeIdp {
    fn with_keys(keys: &[&TestKey]) -> Self {
        let idp = Self::default();
        idp.set_keys(keys);
        idp
    }
    fn set_keys(&self, keys: &[&TestKey]) {
        self.0.lock().unwrap().keys = keys.iter().map(|key| key.jwk.clone()).collect();
    }
    fn state(&self) -> std::sync::MutexGuard<'_, IdpState> {
        self.0.lock().unwrap()
    }
    fn jwks_fetches(&self) -> usize {
        self.state()
            .log
            .iter()
            .filter(|(path, _)| path == "/jwks")
            .count()
    }
}

impl Transport for FakeIdp {
    fn send(&self, request: HttpRequest) -> BoxHttpFuture {
        let state = Arc::clone(&self.0);
        Box::pin(async move {
            let (status, headers, body, slow) = {
                let mut state = state.lock().unwrap();
                let path = request.uri().path().to_string();
                let if_none_match = request
                    .headers()
                    .get(IF_NONE_MATCH)
                    .map(|v| v.to_str().unwrap().to_string());
                state.log.push((path.clone(), if_none_match.clone()));
                let mut headers = Vec::new();
                if let Some(etag) = &state.etag {
                    headers.push((ETAG, etag.clone()));
                }
                if let Some(cache_control) = &state.cache_control {
                    headers.push((CACHE_CONTROL, cache_control.clone()));
                }
                match path.as_str() {
                    "/.well-known/openid-configuration" => (
                        200,
                        Vec::new(),
                        json!({ "issuer": ISSUER, "jwks_uri": format!("{ISSUER}/jwks") })
                            .to_string(),
                        false,
                    ),
                    "/jwks" if state.fail => (500, Vec::new(), String::new(), state.slow),
                    "/jwks" if if_none_match.is_some() && if_none_match == state.etag => {
                        (304, headers, String::new(), state.slow)
                    }
                    "/jwks" => (
                        200,
                        headers,
                        json!({ "keys": state.keys }).to_string(),
                        state.slow,
                    ),
                    _ => (404, Vec::new(), String::new(), false),
                }
            };
            if slow {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            let mut response = Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            Ok(response.body(Bytes::from(body)).unwrap())
        })
    }
}

fn app(
    idp: &FakeIdp,
    clock: &TestClock,
    configure: impl FnOnce(JwtBearerOptions) -> JwtBearerOptions,
) -> WebApplication {
    let mut builder = WebApplication::builder();
    // The handler picks up the HttpClient registered in DI.
    builder.services().add_instance(
        HttpClient::builder()
            .transport(Arc::new(idp.clone()))
            .build(),
    );
    let clock = clock.clone();
    let options = configure(
        JwtBearerOptions::from_authority(ISSUER)
            .with_audience("api")
            .with_clock(move || clock.now()),
    );
    builder
        .services()
        .add_authentication()
        .add_jwt_bearer(options);
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/me", |ctx: RequestContext| async move {
        let user = ctx.user();
        let mut body = user.find_first("sub").unwrap_or_default().to_string();
        if let Some(tenant) = user.find_first("tenant") {
            body.push_str(&format!(" tenant={tenant}"));
        }
        Results::text(StatusCode::OK, body)
    })
    .unwrap()
    .require_authorization();
    app.map_get("/token", |ctx: RequestContext| async move {
        let token = ctx.get_token("access_token").await.unwrap();
        Results::text(StatusCode::OK, token.unwrap_or_default())
    })
    .unwrap()
    .require_authorization();
    app
}

struct Reply {
    status: StatusCode,
    challenge: Option<String>,
    body: String,
}

async fn get(app: &WebApplication, path: &str, token: Option<&str>) -> Reply {
    let mut request = Request::builder().uri(path);
    if let Some(token) = token {
        request = request.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .handle(request.body(Full::new(Bytes::new())).unwrap())
        .await;
    let status = response.status();
    let challenge = response
        .headers()
        .get(WWW_AUTHENTICATE)
        .map(|v| v.to_str().unwrap().to_string());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        challenge,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn invalid_token(description: &str) -> Option<String> {
    Some(format!(
        "Bearer error=\"invalid_token\", error_description=\"{description}\""
    ))
}

#[tokio::test]
async fn discovery_validates_tokens_and_caches_the_keys() {
    let es = TestKey::es256("k1");
    let ed = TestKey::ed25519("k-ed");
    let idp = FakeIdp::with_keys(&[&es, &ed]);
    let app = app(&idp, &TestClock::new(), |o| o);

    let reply = get(&app, "/me", Some(&es.sign(&claims("alice")))).await;
    assert_eq!(
        (reply.status, reply.body.as_str()),
        (StatusCode::OK, "alice")
    );
    let reply = get(&app, "/me", Some(&ed.sign(&claims("bob")))).await;
    assert_eq!((reply.status, reply.body.as_str()), (StatusCode::OK, "bob"));
    // Discovery and the key set were fetched once.
    assert_eq!(idp.state().log.len(), 2);

    let no_token = get(&app, "/me", None).await;
    assert_eq!(no_token.status, StatusCode::UNAUTHORIZED);
    assert_eq!(no_token.challenge.as_deref(), Some("Bearer"));

    let mut cases = Vec::new();
    let mut c = claims("alice");
    c["iss"] = json!("https://evil.test");
    cases.push((c, "The issuer is invalid."));
    let mut c = claims("alice");
    c["aud"] = json!("other-api");
    cases.push((c, "The audience is invalid."));
    let mut c = claims("alice");
    c.as_object_mut().unwrap().remove("aud");
    cases.push((c, "The token has no 'aud' claim."));
    let mut c = claims("alice");
    c["exp"] = json!(now_secs() - 120);
    cases.push((c, "The token expired."));
    for (claims, description) in cases {
        let reply = get(&app, "/me", Some(&es.sign(&claims))).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{description}");
        assert_eq!(reply.challenge, invalid_token(description));
    }

    // A token signed by a key the issuer never published.
    let stranger = TestKey::es256("k1");
    let reply = get(&app, "/me", Some(&stranger.sign(&claims("mallory")))).await;
    assert_eq!(reply.challenge, invalid_token("The signature is invalid."));
}

#[tokio::test]
async fn unknown_keys_refresh_once_and_are_rate_limited() {
    let k1 = TestKey::es256("k1");
    let k2 = TestKey::es256("k2");
    let k3 = TestKey::es256("k3");
    let clock = TestClock::new();
    let idp = FakeIdp::with_keys(&[&k1]);
    let app = app(&idp, &clock, |o| o);
    assert_eq!(
        get(&app, "/me", Some(&k1.sign(&claims("a")))).await.status,
        StatusCode::OK
    );
    assert_eq!(idp.jwks_fetches(), 1);

    // The issuer rotates k2 in: the unknown kid triggers one refresh.
    idp.set_keys(&[&k1, &k2]);
    assert_eq!(
        get(&app, "/me", Some(&k2.sign(&claims("b")))).await.status,
        StatusCode::OK
    );
    assert_eq!(idp.jwks_fetches(), 2);

    // Another unknown kid right away: no refresh within refresh_interval.
    let random = TestKey::es256("random-kid");
    let reply = get(&app, "/me", Some(&random.sign(&claims("x")))).await;
    assert_eq!(
        reply.challenge,
        invalid_token("The signature key was not found.")
    );
    assert_eq!(idp.jwks_fetches(), 2);

    // Later, k3 is rotated in and several requests carrying it arrive while the refresh is in
    // flight: they share one refresh and all succeed.
    clock.advance(6 * MINUTE);
    idp.set_keys(&[&k1, &k2, &k3]);
    idp.state().slow = true;
    let token = k3.sign(&claims("c"));
    let (a, b, c, d) = tokio::join!(
        get(&app, "/me", Some(&token)),
        get(&app, "/me", Some(&token)),
        get(&app, "/me", Some(&token)),
        get(&app, "/me", Some(&token)),
    );
    for reply in [a, b, c, d] {
        assert_eq!(reply.status, StatusCode::OK);
    }
    assert_eq!(idp.jwks_fetches(), 3);

    // A burst of random kids later still causes a single refresh.
    clock.advance(6 * MINUTE);
    let tokens: Vec<String> = (0..4)
        .map(|i| TestKey::es256(&format!("spam-{i}")).sign(&claims("x")))
        .collect();
    let (a, b, c, d) = tokio::join!(
        get(&app, "/me", Some(&tokens[0])),
        get(&app, "/me", Some(&tokens[1])),
        get(&app, "/me", Some(&tokens[2])),
        get(&app, "/me", Some(&tokens[3])),
    );
    for reply in [a, b, c, d] {
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(idp.jwks_fetches(), 4);
}

#[tokio::test]
async fn scheduled_refresh_honours_cache_control_and_etag() {
    let key = TestKey::es256("k1");
    let clock = TestClock::new();
    let idp = FakeIdp::with_keys(&[&key]);
    {
        let mut state = idp.state();
        state.etag = Some("\"v1\"".to_string());
        state.cache_control = Some("public, max-age=600".to_string());
    }
    let app = app(&idp, &clock, |o| o);
    let token = key.sign(&claims("alice"));
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 1);

    // max-age=600 minus up to 10% jitter: not due after 8 minutes, due after 11.
    clock.advance(8 * MINUTE);
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 1);
    clock.advance(3 * MINUTE);
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 2);
    // The refresh revalidated with the ETag and the 304 kept the cached keys.
    let last = idp.state().log.last().cloned().unwrap();
    assert_eq!(last, ("/jwks".to_string(), Some("\"v1\"".to_string())));
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn keeps_the_last_known_keys_when_the_issuer_is_down() {
    let key = TestKey::es256("k1");
    let clock = TestClock::new();
    let idp = FakeIdp::with_keys(&[&key]);
    let app = app(&idp, &clock, |o| o);
    let token = key.sign(&claims("alice"));
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);

    // Past the 12 hour refresh, the issuer fails: the cached keys keep working.
    idp.state().fail = true;
    clock.advance(13 * 60 * MINUTE);
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 2);
    // The failed refresh is retried after refresh_interval, not on every request.
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 2);

    idp.state().fail = false;
    clock.advance(6 * MINUTE);
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 3);
}

#[tokio::test]
async fn an_unreachable_issuer_fails_closed_without_hammering_it() {
    let key = TestKey::es256("k1");
    let clock = TestClock::new();
    let idp = FakeIdp::with_keys(&[&key]);
    idp.state().fail = true;
    let app = app(&idp, &clock, |o| o);
    let token = key.sign(&claims("alice"));

    let reply = get(&app, "/me", Some(&token)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        reply.challenge,
        invalid_token("The signing keys could not be retrieved.")
    );
    get(&app, "/me", Some(&token)).await;
    assert_eq!(idp.jwks_fetches(), 1);

    idp.state().fail = false;
    clock.advance(31);
    assert_eq!(get(&app, "/me", Some(&token)).await.status, StatusCode::OK);
    assert_eq!(idp.jwks_fetches(), 2);
}

#[tokio::test]
async fn rejects_algorithm_confusion_and_unusable_keys() {
    let es = TestKey::es256("k1");
    let secret = b"a-shared-secret-of-at-least-32-bytes!";
    let hmac_jwk = json!({ "kty": "oct", "kid": "hmac", "k": URL_SAFE_NO_PAD.encode(secret) });
    let enc = TestKey::es256("enc");
    let mut enc_jwk = enc.jwk.clone();
    enc_jwk["use"] = json!("enc");
    let idp = FakeIdp::default();
    idp.state().keys = vec![es.jwk.clone(), hmac_jwk.clone(), enc_jwk.clone()];
    let app = app(&idp, &TestClock::new(), |o| o);

    // Only the ES256 key is usable.
    let set: JwkSet =
        serde_json::from_value(json!({ "keys": [es.jwk, hmac_jwk, enc_jwk] })).unwrap();
    let configuration = SigningConfiguration::from_jwk_set(&set, None);
    let kids: Vec<_> = configuration.keys().iter().map(|k| k.kid()).collect();
    assert_eq!(kids, vec![Some("k1")]);

    // An HS256 token "signed" with a published key is refused before any key is tried.
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("hmac".to_string());
    let hs = encode(
        &header,
        &claims("mallory"),
        &EncodingKey::from_secret(secret),
    )
    .unwrap();
    let reply = get(&app, "/me", Some(&hs)).await;
    assert_eq!(
        reply.challenge,
        invalid_token("The signing algorithm is not allowed.")
    );

    // alg "none" is not even parsed.
    let none = format!(
        "{}.{}.",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(claims("mallory").to_string())
    );
    let reply = get(&app, "/me", Some(&none)).await;
    assert_eq!(reply.challenge, invalid_token("The token is malformed."));

    // A signature from the encryption key is not accepted; the signing key still works.
    let reply = get(&app, "/me", Some(&enc.sign(&claims("mallory")))).await;
    assert_eq!(
        reply.challenge,
        invalid_token("The signature key was not found.")
    );
    let reply = get(&app, "/me", Some(&es.sign(&claims("alice")))).await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn events_and_save_token() {
    let key = TestKey::es256("k1");
    let set: JwkSet = serde_json::from_value(json!({ "keys": [key.jwk] })).unwrap();
    let failures = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&failures);

    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(
        JwtBearerOptions::from_jwk_set(&set)
            .with_issuer(ISSUER)
            .with_audience("api")
            .with_save_token(true)
            .with_events(move |events| {
                events
                    .on_message_received(|mut ctx| async move {
                        // WebSocket-style clients send the token in the query string.
                        if ctx.token.is_none()
                            && let Some(token) = ctx
                                .request
                                .query()
                                .and_then(|q| q.strip_prefix("access_token="))
                        {
                            ctx.token = Some(token.to_string());
                        }
                        ctx
                    })
                    .on_token_validated(|mut ctx| async move {
                        if ctx.principal.find_first("jti") == Some("revoked") {
                            ctx.fail("The token was revoked.");
                        } else {
                            ctx.principal.claims.push(Claim::new("tenant", "acme"));
                        }
                        ctx
                    })
                    .on_authentication_failed(move |ctx| {
                        let seen = Arc::clone(&seen);
                        async move {
                            seen.lock().unwrap().push(ctx.error.to_string());
                            ctx
                        }
                    })
                    .on_challenge(|mut ctx| async move {
                        if ctx.authentication_failure.as_deref() == Some("The token was revoked.") {
                            ctx.handle_response(Results::text(StatusCode::UNAUTHORIZED, "revoked"));
                        }
                        ctx
                    });
            }),
    );
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    let app = {
        app.map_get("/me", |ctx: RequestContext| async move {
            let user = ctx.user();
            let body = format!(
                "{} tenant={}",
                user.find_first("sub").unwrap_or_default(),
                user.find_first("tenant").unwrap_or_default()
            );
            Results::text(StatusCode::OK, body)
        })
        .unwrap()
        .require_authorization();
        app.map_get("/token", |ctx: RequestContext| async move {
            let token = ctx.get_token("access_token").await.unwrap();
            Results::text(StatusCode::OK, token.unwrap_or_default())
        })
        .unwrap()
        .require_authorization();
        app
    };

    let token = key.sign(&claims("alice"));
    let reply = get(&app, "/me", Some(&token)).await;
    assert_eq!(reply.body, "alice tenant=acme");
    let reply = get(&app, &format!("/me?access_token={token}"), None).await;
    assert_eq!(
        (reply.status, reply.body.as_str()),
        (StatusCode::OK, "alice tenant=acme")
    );
    assert_eq!(get(&app, "/token", Some(&token)).await.body, token);

    let mut revoked = claims("alice");
    revoked["jti"] = json!("revoked");
    let reply = get(&app, "/me", Some(&key.sign(&revoked))).await;
    assert_eq!(
        (reply.status, reply.body.as_str()),
        (StatusCode::UNAUTHORIZED, "revoked")
    );

    let mut expired = claims("alice");
    expired["exp"] = json!(now_secs() - 120);
    let reply = get(&app, "/me", Some(&key.sign(&expired))).await;
    assert_eq!(reply.challenge, invalid_token("The token expired."));
    assert_eq!(*failures.lock().unwrap(), vec!["The token expired."]);
}

#[test]
fn invalid_configurations_fail_the_build() {
    let set: JwkSet =
        serde_json::from_value(json!({ "keys": [TestKey::es256("k1").jwk] })).unwrap();
    let cases: Vec<(JwtBearerOptions, &str)> = vec![
        (
            JwtBearerOptions::from_authority(ISSUER),
            "requires an audience",
        ),
        (
            JwtBearerOptions::from_authority("http://id.test").with_audience("api"),
            "must use https",
        ),
        (
            JwtBearerOptions::from_jwk_set(&set)
                .with_audience("api")
                .with_valid_algorithms([Algorithm::RS256, Algorithm::HS256]),
            "only accept asymmetric algorithms",
        ),
        (
            JwtBearerOptions::from_jwk_set(&JwkSet { keys: Vec::new() }).with_audience("api"),
            "no usable signing keys",
        ),
        (
            JwtBearerOptions::from_jwks_uri(format!("{ISSUER}/jwks"))
                .with_audience("api")
                .with_refresh_intervals(Duration::from_secs(60), Duration::from_secs(600)),
            "must not exceed",
        ),
    ];
    for (options, expected) in cases {
        let mut builder = WebApplication::builder();
        builder
            .services()
            .add_authentication()
            .add_jwt_bearer(options);
        let error = builder
            .try_build()
            .err()
            .expect("build must fail")
            .to_string();
        assert!(error.contains(expected), "{expected}: {error}");
    }

    // http metadata is allowed when explicitly opted in (development).
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(
        JwtBearerOptions::from_authority("http://localhost:8080")
            .with_audience("api")
            .with_require_https_metadata(false),
    );
    assert!(builder.try_build().is_ok());
}

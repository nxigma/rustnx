//! OAuth sign-in (generic, Google, Microsoft, GitHub) against fake providers. Their token
//! endpoints enforce single-use codes, the client credentials, the redirect URI, and PKCE; the
//! GitHub fake reports errors with `200 OK` like the real one.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::header::{AUTHORIZATION, USER_AGENT};
use http::{Response, StatusCode};
use rustnx_auth::{
    AuthContextExt, AuthServiceCollectionExt, AuthWebApplicationExt, AuthenticationBuilder,
    AuthenticationContextExt, AuthenticationProperties, Claim, ClientAuthenticationMethod,
};
use rustnx_http::{BoxHttpFuture, HttpClient, HttpRequest, Transport};
use rustnx_web::{DataProtectionServiceCollectionExt, RequestContext, Results, WebApplication};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::{Browser, Reply, TestClock, form_encode, parse_query, query_param};

struct Grant {
    client_id: String,
    redirect_uri: String,
    code_challenge: Option<String>,
    user: String,
}

#[derive(Default)]
struct ProviderState {
    grants: HashMap<String, Grant>,
    next_code: usize,
    /// Authorization header values seen at token endpoints (Basic credentials).
    token_authorization: Vec<Option<String>>,
    /// `(path, user agent)` of every API request.
    api_requests: Vec<(String, Option<String>)>,
}

/// One fake for every provider: requests are routed by host and path.
#[derive(Clone, Default)]
struct FakeProviders {
    state: Arc<Mutex<ProviderState>>,
}

impl FakeProviders {
    /// The user approves the authorization request at `authorize_url`.
    fn approve(&self, authorize_url: &str, user: &str) -> String {
        let param = |name: &str| query_param(authorize_url, name);
        let mut state = self.state.lock().unwrap();
        state.next_code += 1;
        let code = format!("code-{}", state.next_code);
        state.grants.insert(
            code.clone(),
            Grant {
                client_id: param("client_id").unwrap(),
                redirect_uri: param("redirect_uri").unwrap(),
                code_challenge: param("code_challenge"),
                user: user.to_string(),
            },
        );
        code
    }

    /// Checks a token request; returns the user the code was issued for.
    fn redeem(
        &self,
        form: &[(String, String)],
        authorization: Option<&str>,
    ) -> Result<String, &'static str> {
        let field = |name: &str| form.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let mut state = self.state.lock().unwrap();
        state
            .token_authorization
            .push(authorization.map(str::to_string));
        let Some(grant) = field("code").and_then(|code| state.grants.remove(&code)) else {
            return Err("bad_verification_code");
        };
        let (client_id, secret) = match authorization.and_then(|a| a.strip_prefix("Basic ")) {
            Some(basic) => {
                let decoded = String::from_utf8(STANDARD.decode(basic).unwrap()).unwrap();
                let (id, secret) = decoded.split_once(':').unwrap();
                (Some(id.to_string()), Some(secret.to_string()))
            }
            None => (field("client_id"), field("client_secret")),
        };
        if field("grant_type").as_deref() != Some("authorization_code")
            || client_id != Some(grant.client_id.clone())
            || secret.as_deref() != Some("s3cret")
            || field("redirect_uri") != Some(grant.redirect_uri.clone())
        {
            return Err("invalid_client");
        }
        if let Some(challenge) = &grant.code_challenge {
            let verifier = field("code_verifier").unwrap_or_default();
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != *challenge {
                return Err("invalid_grant");
            }
        }
        Ok(grant.user)
    }

    fn route(&self, request: &HttpRequest) -> (u16, Value) {
        let uri = request.uri();
        let host = uri.host().unwrap_or_default();
        let path = uri.path();
        let header = |name| {
            request
                .headers()
                .get(name)
                .map(|v: &http::HeaderValue| v.to_str().unwrap().to_string())
        };
        let form = || parse_query(std::str::from_utf8(request.body()).unwrap());
        let bearer = || {
            header(AUTHORIZATION)
                .and_then(|value| value.strip_prefix("Bearer at-").map(str::to_string))
        };
        if request.method() == "GET" {
            self.state
                .lock()
                .unwrap()
                .api_requests
                .push((format!("{host}{path}"), header(USER_AGENT)));
        }
        match (host, path) {
            // GitHub: errors come back as 200 with an `error` field.
            ("github.com", "/login/oauth/access_token") => {
                match self.redeem(&form(), header(AUTHORIZATION).as_deref()) {
                    Ok(user) => (
                        200,
                        json!({ "access_token": format!("at-{user}"), "token_type": "bearer",
                                "scope": "read:user,user:email" }),
                    ),
                    Err(error) => (
                        200,
                        json!({ "error": error, "error_description": "The code is wrong." }),
                    ),
                }
            }
            ("api.github.com", "/user") => match bearer().as_deref() {
                Some("octo") => (
                    200,
                    json!({ "id": 1001, "login": "octo", "name": null, "email": null,
                            "avatar_url": "https://avatars.test/1001",
                            "html_url": "https://github.com/octo" }),
                ),
                _ => (401, json!({ "message": "Bad credentials" })),
            },
            ("api.github.com", "/user/emails") => (
                200,
                json!([
                    { "email": "old@octo.test", "primary": false, "verified": true },
                    { "email": "unverified@octo.test", "primary": true, "verified": false },
                    { "email": "octo@octo.test", "primary": true, "verified": true },
                ]),
            ),
            ("oauth2.googleapis.com", "/token")
            | ("login.microsoftonline.com", _)
            | ("oauth.test", "/token") => {
                if host == "login.microsoftonline.com" && path != "/contoso.test/oauth2/v2.0/token"
                {
                    return (404, json!({}));
                }
                match self.redeem(&form(), header(AUTHORIZATION).as_deref()) {
                    Ok(user) => (
                        200,
                        json!({ "access_token": format!("at-{user}"), "token_type": "Bearer",
                                "refresh_token": "rt-1",
                                // Some providers send numbers as strings.
                                "expires_in": "3600" }),
                    ),
                    Err(error) => (400, json!({ "error": error })),
                }
            }
            ("openidconnect.googleapis.com", "/v1/userinfo") => (
                200,
                json!({ "sub": "g-1", "name": "Grace", "given_name": "Grace",
                        "email": "grace@gmail.test", "email_verified": true }),
            ),
            ("graph.microsoft.com", "/v1.0/me") => (
                200,
                json!({ "id": "m-1", "displayName": "Mae", "givenName": "Mae",
                        "surname": "Jemison", "mail": null,
                        "userPrincipalName": "mae@contoso.test" }),
            ),
            ("oauth.test", "/me") => match bearer().as_deref() {
                Some(user) => (
                    200,
                    json!({ "user_id": user, "profile": { "display": user.to_uppercase() },
                            "banned": user == "mallory" }),
                ),
                None => (401, json!({})),
            },
            ("oauth.test", "/orgs") => (200, json!(["admins"])),
            _ => (404, json!({})),
        }
    }
}

impl Transport for FakeProviders {
    fn send(&self, request: HttpRequest) -> BoxHttpFuture {
        let providers = self.clone();
        Box::pin(async move {
            let (status, body) = providers.route(&request);
            Ok(Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Bytes::from(body.to_string()))
                .unwrap())
        })
    }
}

fn app(
    providers: &FakeProviders,
    register: impl FnOnce(AuthenticationBuilder<'_>) -> AuthenticationBuilder<'_>,
) -> WebApplication {
    let mut builder = WebApplication::builder();
    builder.services().add_data_protection(|_| {}).unwrap();
    builder.services().add_instance(
        HttpClient::builder()
            .transport(Arc::new(providers.clone()))
            .build(),
    );
    let auth = builder
        .services()
        .add_authentication()
        .add_cookie_authentication(|_| {})
        .set_default_scheme("Cookies");
    let _ = register(auth);
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    // `/login/{scheme}?returnUrl=...` starts sign-in with that provider.
    app.map_get("/login/{scheme}", |ctx: RequestContext| async move {
        let scheme = ctx.path().trim_start_matches("/login/").to_string();
        let mut properties = AuthenticationProperties::new();
        if let Some(url) = ctx.query().and_then(|q| q.strip_prefix("returnUrl=")) {
            properties = properties.with_redirect_uri(url);
        }
        ctx.challenge_with_scheme(&scheme, &properties).await
    })
    .unwrap();
    app.map_get("/me", |ctx: RequestContext| async move {
        let user = ctx.user();
        let mut claims: Vec<String> = user
            .claims
            .iter()
            .map(|c| format!("{}={}", c.claim_type, c.value))
            .collect();
        claims.sort();
        let mut tokens = Vec::new();
        for name in ["access_token", "refresh_token", "token_type", "expires_at"] {
            if let Some(value) = ctx.get_token(name).await.unwrap() {
                tokens.push(format!("{name}={value}"));
            }
        }
        Results::text(
            StatusCode::OK,
            format!("{} | {}", claims.join(" "), tokens.join(" ")),
        )
    })
    .unwrap();
    app
}

/// Starts sign-in with `scheme`, approves as `user`, and returns the callback reply.
async fn sign_in(
    app: &WebApplication,
    providers: &FakeProviders,
    browser: &mut Browser,
    scheme: &str,
    user: &str,
) -> (String, Reply) {
    let reply = browser
        .get(app, &format!("/login/{scheme}?returnUrl=/me"))
        .await;
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    let authorize = reply.location.unwrap();
    let code = providers.approve(&authorize, user);
    let reply = callback(app, browser, &authorize, &code).await;
    (authorize, reply)
}

async fn callback(
    app: &WebApplication,
    browser: &mut Browser,
    authorize: &str,
    code: &str,
) -> Reply {
    let redirect_uri = query_param(authorize, "redirect_uri").unwrap();
    let path = redirect_uri.trim_start_matches("http://app.test");
    let state = query_param(authorize, "state").unwrap();
    browser
        .get(
            app,
            &format!(
                "{path}?code={}&state={}",
                form_encode(code),
                form_encode(&state)
            ),
        )
        .await
}

#[tokio::test]
async fn github_sign_in_with_hidden_email() {
    let providers = FakeProviders::default();
    let app = app(&providers, |auth| {
        auth.add_github(|o| {
            o.with_client_id("gh-app").with_client_secret("s3cret");
        })
    });
    let mut browser = Browser::default();

    let (authorize, reply) = sign_in(&app, &providers, &mut browser, "GitHub", "octo").await;
    assert!(authorize.starts_with("https://github.com/login/oauth/authorize?"));
    let param = |name: &str| query_param(&authorize, name);
    assert_eq!(param("client_id").as_deref(), Some("gh-app"));
    assert_eq!(param("scope").as_deref(), Some("read:user user:email"));
    assert_eq!(param("response_type").as_deref(), Some("code"));
    assert_eq!(
        param("redirect_uri").as_deref(),
        Some("http://app.test/signin-github")
    );
    assert_eq!(param("code_challenge_method").as_deref(), Some("S256"));
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(reply.location.as_deref(), Some("/me"));
    assert!(
        !browser.has_cookie_starting_with(".RustNX.Correlation."),
        "the correlation cookie is deleted"
    );

    let me = browser.get(&app, "/me").await.body;
    // The profile hides the email: the primary verified one comes from /user/emails. The name
    // falls back to the login.
    assert_eq!(
        me,
        "email=octo@octo.test name=octo picture=https://avatars.test/1001 \
         preferred_username=octo sub=1001 urn:github:url=https://github.com/octo | "
    );
    // GitHub's API rejects requests without a User-Agent.
    let requests = providers.state.lock().unwrap().api_requests.clone();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|(_, agent)| agent.as_deref().is_some_and(|a| a.starts_with("RustNX/")))
    );

    // A replayed callback fails (correlation is single-use)...
    let code = providers.approve(&authorize, "octo");
    let replay = callback(&app, &mut browser, &authorize, &code).await;
    assert_eq!(replay.detail().as_deref(), Some("Correlation failed."));
    // ...and a used code is refused even though GitHub answers 200.
    let mut fresh = Browser::default();
    let reply = fresh.get(&app, "/login/GitHub").await;
    let authorize = reply.location.unwrap();
    let reply = callback(&app, &mut fresh, &authorize, "code-1").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        reply.detail().as_deref(),
        Some("the token endpoint rejected the code (bad_verification_code: The code is wrong.)")
    );
}

#[tokio::test]
async fn google_and_microsoft_side_by_side() {
    let providers = FakeProviders::default();
    let clock = TestClock::new();
    let app = app(&providers, |auth| {
        let clock_google = clock.clone();
        auth.add_google(move |o| {
            o.with_client_id("g-app")
                .with_client_secret("s3cret")
                .with_authorization_parameter("access_type", "offline")
                .with_save_tokens(true)
                .with_clock(move || clock_google.now());
        })
        .add_microsoft_account(|o| {
            o.with_client_id("m-app")
                .with_client_secret("s3cret")
                .with_microsoft_tenant("contoso.test")
                .with_client_authentication(ClientAuthenticationMethod::ClientSecretBasic);
        })
    });

    let mut google = Browser::default();
    let (authorize, reply) = sign_in(&app, &providers, &mut google, "Google", "grace").await;
    assert!(authorize.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    assert_eq!(
        query_param(&authorize, "scope").as_deref(),
        Some("openid profile email")
    );
    assert_eq!(
        query_param(&authorize, "access_type").as_deref(),
        Some("offline")
    );
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(
        google.get(&app, "/me").await.body,
        "email=grace@gmail.test email_verified=true given_name=Grace name=Grace sub=g-1 | \
         access_token=at-grace refresh_token=rt-1 token_type=Bearer \
         expires_at=2027-01-15T09:00:00Z"
    );
    // Google's client sent its secret in the body.
    assert_eq!(
        providers.state.lock().unwrap().token_authorization.last(),
        Some(&None)
    );

    let mut microsoft = Browser::default();
    let (authorize, reply) = sign_in(&app, &providers, &mut microsoft, "Microsoft", "mae").await;
    assert!(
        authorize
            .starts_with("https://login.microsoftonline.com/contoso.test/oauth2/v2.0/authorize?"),
        "{authorize}"
    );
    assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.body);
    assert_eq!(
        query_param(&authorize, "redirect_uri").as_deref(),
        Some("http://app.test/signin-microsoft")
    );
    // mail is null: the email falls back to userPrincipalName. Tokens were not saved.
    assert_eq!(
        microsoft.get(&app, "/me").await.body,
        "email=mae@contoso.test family_name=Jemison given_name=Mae name=Mae sub=m-1 | "
    );
    let basic = providers
        .state
        .lock()
        .unwrap()
        .token_authorization
        .last()
        .cloned();
    assert!(basic.flatten().is_some_and(|b| b.starts_with("Basic ")));

    // Each provider's state is protected for its own scheme: a Google state does not work at
    // the Microsoft callback.
    let mut browser = Browser::default();
    let reply = browser.get(&app, "/login/Google").await;
    let state = query_param(&reply.location.unwrap(), "state").unwrap();
    let reply = browser
        .get(
            &app,
            &format!("/signin-microsoft?code=x&state={}", form_encode(&state)),
        )
        .await;
    assert_eq!(reply.detail().as_deref(), Some("The state is invalid."));
}

#[tokio::test]
async fn generic_oauth_with_claim_actions_and_events() {
    let providers = FakeProviders::default();
    let app = app(&providers, |auth| {
        auth.add_oauth(|o| {
            o.with_scheme_name("Corp")
                .with_client_id("corp-app")
                .with_client_secret("s3cret")
                .with_authorization_endpoint("https://oauth.test/authorize")
                .with_token_endpoint("https://oauth.test/token")
                .with_user_information_endpoint("https://oauth.test/me")
                .with_callback_path("/signin-corp")
                .with_scope("profile")
                .with_access_denied_path("/denied")
                .with_claim_actions(|actions| {
                    actions
                        .map_json_key("sub", "user_id")
                        .map_json_sub_key("name", "profile", "display");
                })
                .with_events(|events| {
                    events
                        .on_redirect_to_authorization_endpoint(|mut ctx| async move {
                            if ctx.request.headers().contains_key("x-api") {
                                ctx.handle_response(Results::status(StatusCode::UNAUTHORIZED));
                            } else {
                                ctx.set_parameter("prompt", "consent");
                            }
                            ctx
                        })
                        .on_creating_ticket(|mut ctx| async move {
                            if ctx.user["banned"] == json!(true) {
                                ctx.fail("This account is banned.");
                                return ctx;
                            }
                            // Call the provider again with the access token.
                            let request = http::Request::builder()
                                .uri("https://oauth.test/orgs")
                                .header(
                                    AUTHORIZATION,
                                    format!("Bearer {}", ctx.tokens.access_token),
                                )
                                .body(Bytes::new())
                                .unwrap();
                            let orgs = ctx.http_client.send(request).await.unwrap();
                            let orgs: Vec<String> = serde_json::from_slice(orgs.body()).unwrap();
                            for org in orgs {
                                ctx.principal.claims.push(Claim::new("role", org));
                            }
                            ctx
                        })
                        .on_remote_failure(|mut ctx| async move {
                            if ctx.failure == "This account is banned." {
                                ctx.handle_response(Results::text(StatusCode::FORBIDDEN, "banned"));
                            }
                            ctx
                        });
                });
        })
    });

    let mut browser = Browser::default();
    let (authorize, reply) = sign_in(&app, &providers, &mut browser, "Corp", "ada").await;
    assert!(authorize.starts_with("https://oauth.test/authorize?"));
    assert_eq!(
        query_param(&authorize, "prompt").as_deref(),
        Some("consent")
    );
    assert_eq!(query_param(&authorize, "scope").as_deref(), Some("profile"));
    assert_eq!(reply.location.as_deref(), Some("/me"), "{}", reply.body);
    assert_eq!(
        browser.get(&app, "/me").await.body,
        "name=ADA role=admins sub=ada | "
    );

    // on_creating_ticket can refuse a user; on_remote_failure shapes the answer.
    let (_, reply) = sign_in(&app, &providers, &mut Browser::default(), "Corp", "mallory").await;
    assert_eq!(
        (reply.status, reply.body.as_str()),
        (StatusCode::FORBIDDEN, "banned")
    );

    // The redirect event can answer API clients itself.
    let mut api = Browser::default();
    let reply = api
        .get_with_header(&app, "/login/Corp", ("x-api", "1"))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    // The user declined: redirect to access_denied_path with the return URL.
    let mut browser = Browser::default();
    let reply = browser.get(&app, "/login/Corp?returnUrl=/me").await;
    let state = query_param(&reply.location.unwrap(), "state").unwrap();
    let reply = browser
        .get(
            &app,
            &format!(
                "/signin-corp?error=access_denied&state={}",
                form_encode(&state)
            ),
        )
        .await;
    assert_eq!(reply.location.as_deref(), Some("/denied?ReturnUrl=%2Fme"));

    // A callback from another browser (login CSRF) has no correlation cookie.
    let mut attacker = Browser::default();
    let reply = attacker.get(&app, "/login/Corp").await;
    let authorize = reply.location.unwrap();
    let code = providers.approve(&authorize, "mallory");
    let mut victim = Browser::default();
    let reply = callback(&app, &mut victim, &authorize, &code).await;
    assert_eq!(reply.detail().as_deref(), Some("Correlation failed."));
    assert!(victim.cookie(".RustNX.Cookies").is_none());

    // An absolute return URL is never followed.
    let mut browser = Browser::default();
    let reply = browser
        .get(&app, "/login/Corp?returnUrl=https://evil.test/")
        .await;
    let authorize = reply.location.unwrap();
    let code = providers.approve(&authorize, "ada");
    let reply = callback(&app, &mut browser, &authorize, &code).await;
    assert_eq!(reply.location.as_deref(), Some("/"));
}

#[test]
fn invalid_configurations_fail_the_build() {
    let build = |data_protection: bool, register: fn(AuthenticationBuilder<'_>)| {
        let mut builder = WebApplication::builder();
        if data_protection {
            builder.services().add_data_protection(|_| {}).unwrap();
        }
        register(builder.services().add_authentication());
        builder.try_build().err().map(|e| e.to_string())
    };
    assert!(
        build(true, |auth| {
            auth.add_github(|o| {
                o.with_client_id("id").with_client_secret("s3cret");
            });
        })
        .is_none()
    );
    let error = build(true, |auth| {
        auth.add_google(|_| {});
    });
    assert!(error.unwrap().contains("Google: client_id is required"));
    let error = build(false, |auth| {
        auth.add_microsoft_account(|o| {
            o.with_client_id("id").with_client_secret("s3cret");
        });
    });
    assert!(
        error
            .unwrap()
            .contains("Microsoft requires a DataProtectionProvider")
    );
    let error = build(true, |auth| {
        auth.add_oauth(|o| {
            o.with_client_id("id")
                .with_authorization_endpoint("https://oauth.test/authorize")
                .with_token_endpoint("https://oauth.test/token");
        });
    });
    assert!(error.unwrap().contains("callback_path is required"));
}

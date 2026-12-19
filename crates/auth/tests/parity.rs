//! ASP.NET Core authentication-core parity: default-scheme-only authentication, ticket-carrying
//! results, default-scheme fallbacks, request handlers, policy schemes, sign-in rules, browser
//! redirects, and the extra `AuthenticationProperties` fields.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    AuthFuture, AuthResponseFuture, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, AuthenticationHandler, AuthenticationProperties, AuthenticationResult,
    AuthenticationService, AuthenticationTicket, Claim, ClaimsPrincipal, FromUser,
    HandleRequestFuture,
};
use rustnx_web::{FromServices, RequestContext, Results, WebApplication, WebResponse};

fn req(path: &str) -> Request<Empty<bytes::Bytes>> {
    Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Empty::new())
        .unwrap()
}

async fn body_text(res: WebResponse) -> String {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn principal(scheme: &str, claims: &[(&str, &str)]) -> ClaimsPrincipal {
    ClaimsPrincipal::authenticated(
        scheme,
        claims.iter().map(|(t, v)| Claim::new(*t, *v)).collect(),
    )
}

type Log = Arc<Mutex<Vec<String>>>;

/// Configurable test scheme that records every operation it runs.
struct TestScheme {
    name: &'static str,
    result: AuthenticationResult,
    browser: bool,
    can_sign_in: bool,
    callback_path: Option<&'static str>,
    log: Log,
}

impl TestScheme {
    fn new(name: &'static str, result: AuthenticationResult, log: &Log) -> Self {
        Self {
            name,
            result,
            browser: false,
            can_sign_in: false,
            callback_path: None,
            log: Arc::clone(log),
        }
    }

    fn record(&self, event: impl Into<String>) {
        self.log.lock().unwrap().push(event.into());
    }
}

fn tagged(name: &str) -> WebResponse {
    let mut response = Results::status(StatusCode::OK);
    response
        .headers_mut()
        .insert("x-scheme", HeaderValue::from_str(name).unwrap());
    response
}

impl AuthenticationHandler for TestScheme {
    fn name(&self) -> &str {
        self.name
    }

    fn is_browser_scheme(&self) -> bool {
        self.browser
    }

    fn authenticate(&self, _context: &RequestContext) -> AuthFuture<'_> {
        self.record(format!("authenticate:{}", self.name));
        let result = self.result.clone();
        Box::pin(async move { result })
    }

    fn handles_requests(&self) -> bool {
        self.callback_path.is_some()
    }

    fn handle_request<'a>(&'a self, context: &'a RequestContext) -> HandleRequestFuture<'a> {
        let hit = self.callback_path == Some(context.path());
        Box::pin(async move {
            if hit {
                self.record(format!("callback:{}", self.name));
                Ok(Some(Results::text(StatusCode::OK, "callback handled")))
            } else {
                Ok(None)
            }
        })
    }

    fn sign_in<'a>(
        &'a self,
        _context: &'a RequestContext,
        ticket: &'a AuthenticationTicket,
    ) -> AuthResponseFuture<'a> {
        if !self.can_sign_in {
            return Box::pin(async move {
                Err(rustnx_web::WebError::Internal(format!(
                    "authentication scheme '{}' does not support sign_in",
                    self.name
                )))
            });
        }
        self.record(format!(
            "sign_in:{}:{}",
            self.name,
            ticket.scheme().unwrap_or("none")
        ));
        Box::pin(async move { Ok(tagged(self.name)) })
    }

    fn sign_out<'a>(
        &'a self,
        _context: &'a RequestContext,
        _properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        self.record(format!("sign_out:{}", self.name));
        Box::pin(async move { Ok(tagged(self.name)) })
    }
}

/// Bearer-like scheme that only implements `authenticate`, keeping every default.
struct MinimalScheme(&'static str);

impl AuthenticationHandler for MinimalScheme {
    fn name(&self) -> &str {
        self.0
    }

    fn authenticate(&self, _context: &RequestContext) -> AuthFuture<'_> {
        Box::pin(async { AuthenticationResult::NoResult })
    }
}

#[tokio::test]
async fn middleware_authenticates_with_the_default_scheme_only() {
    let log = Log::default();
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(
            TestScheme::new("Primary", AuthenticationResult::NoResult, &log),
            true,
        )
        .add_scheme(
            TestScheme::new(
                "Secondary",
                AuthenticationResult::success_for(
                    principal("Secondary", &[("sub", "s")]),
                    "Secondary",
                ),
                &log,
            ),
            false,
        );
    let mut app = builder.build();
    app.use_authentication();
    app.map_get("/me", |FromUser(user): FromUser| async move {
        Results::text(StatusCode::OK, user.is_authenticated.to_string())
    })
    .unwrap();

    let response = app.handle(req("/me")).await;
    assert_eq!(body_text(response).await, "false");
    assert_eq!(*log.lock().unwrap(), vec!["authenticate:Primary"]);
}

#[tokio::test]
async fn authentication_result_carries_ticket_and_failure_properties() {
    let ticket = AuthenticationTicket::new(
        principal("Cookie", &[("sub", "u1")]),
        AuthenticationProperties::new().with_persistent(true),
        "Cookie",
    );
    let success = AuthenticationResult::success(ticket.clone());
    assert!(success.succeeded());
    assert_eq!(success.ticket(), Some(&ticket));
    assert_eq!(success.principal().and_then(|p| p.subject()), Some("u1"));
    assert!(success.properties().unwrap().is_persistent());
    assert_eq!(success.failure(), None);

    let failure = AuthenticationResult::fail_with_properties(
        "state mismatch",
        AuthenticationProperties::new().with_redirect_uri("/orders"),
    );
    assert!(!failure.succeeded());
    assert_eq!(failure.failure(), Some("state mismatch"));
    assert_eq!(
        failure.properties().unwrap().redirect_uri(),
        Some("/orders")
    );
    assert!(AuthenticationResult::NoResult.is_none());
    assert!(AuthenticationResult::fail("bad").properties().is_none());
}

#[test]
fn default_schemes_fall_back_like_aspnet_core() {
    let handlers: Vec<Arc<dyn AuthenticationHandler>> = vec![
        Arc::new(MinimalScheme("Main")),
        Arc::new(MinimalScheme("Challenger")),
        Arc::new(MinimalScheme("Cookie")),
    ];
    let service = AuthenticationService::new(Some("Main".into()), handlers)
        .with_default_challenge_scheme("Challenger")
        .with_default_sign_in_scheme("Cookie");
    service.validate().unwrap();

    assert_eq!(service.default_authenticate_scheme(), Some("Main"));
    assert_eq!(service.default_challenge_scheme(), Some("Challenger"));
    // Forbid falls back to the challenge default, sign-out to the sign-in default.
    assert_eq!(service.default_forbid_scheme(), Some("Challenger"));
    assert_eq!(service.default_sign_in_scheme(), Some("Cookie"));
    assert_eq!(service.default_sign_out_scheme(), Some("Cookie"));

    let service = service.with_default_forbid_scheme("Main");
    assert_eq!(service.default_forbid_scheme(), Some("Main"));
}

#[tokio::test]
async fn request_handler_answers_its_callback_before_authentication() {
    let log = Log::default();
    let mut remote = TestScheme::new("Remote", AuthenticationResult::NoResult, &log);
    remote.callback_path = Some("/signin-remote");

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(remote, true);
    let mut app = builder.build();
    app.use_authentication();
    app.map_get("/signin-remote", || async {
        Results::text(StatusCode::OK, "endpoint")
    })
    .unwrap();
    app.map_get("/other", || async {
        Results::text(StatusCode::OK, "endpoint")
    })
    .unwrap();

    let callback = app.handle(req("/signin-remote")).await;
    assert_eq!(body_text(callback).await, "callback handled");
    assert_eq!(*log.lock().unwrap(), vec!["callback:Remote"]);

    log.lock().unwrap().clear();
    let other = app.handle(req("/other")).await;
    assert_eq!(body_text(other).await, "endpoint");
    assert_eq!(*log.lock().unwrap(), vec!["authenticate:Remote"]);
}

#[tokio::test]
async fn policy_schemes_authenticate_merge_and_challenge_through_their_schemes() {
    let log = Log::default();
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(
            TestScheme::new(
                "Cookie",
                AuthenticationResult::success_for(principal("Cookie", &[("sub", "u1")]), "Cookie"),
                &log,
            ),
            true,
        )
        .add_scheme(
            TestScheme::new(
                "Token",
                AuthenticationResult::success_for(principal("Token", &[("role", "api")]), "Token"),
                &log,
            ),
            false,
        )
        .add_scheme(
            TestScheme::new("Basic", AuthenticationResult::NoResult, &log),
            false,
        )
        .add_scheme(
            TestScheme::new("Digest", AuthenticationResult::NoResult, &log),
            false,
        );
    builder
        .services()
        .add_authorization()
        .add_policy("api", |p| {
            p.require_role("api")
                .add_authentication_schemes(["Cookie", "Token"])
        })
        .add_policy("legacy", |p| {
            p.require_authenticated_user()
                .add_authentication_schemes(["Basic", "Digest"])
        });
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/api", |FromUser(user): FromUser| async move {
        let roles = user.roles().join(",");
        Results::text(
            StatusCode::OK,
            format!("{}|{}", user.subject().unwrap_or("-"), roles),
        )
    })
    .unwrap()
    .require_authorization_policy("api");
    app.map_get("/legacy", || async {
        Results::text(StatusCode::OK, "legacy")
    })
    .unwrap()
    .require_authorization_policy("legacy");

    // Cookie (default) provides `sub`, Token provides the `api` role: merged, the policy passes.
    let api = app.handle(req("/api")).await;
    assert_eq!(api.status(), StatusCode::OK);
    assert_eq!(body_text(api).await, "u1|api");
    // The default scheme already ran in the middleware: the policy reuses its cached result.
    assert_eq!(
        *log.lock().unwrap(),
        vec!["authenticate:Cookie", "authenticate:Token"]
    );
    log.lock().unwrap().clear();

    // Neither legacy scheme authenticates: challenge both, combining WWW-Authenticate.
    let legacy = app.handle(req("/legacy")).await;
    assert_eq!(legacy.status(), StatusCode::UNAUTHORIZED);
    let challenges: Vec<_> = legacy
        .headers()
        .get_all(header::WWW_AUTHENTICATE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert_eq!(challenges, vec!["Basic", "Digest"]);
}

#[tokio::test]
async fn sign_in_requires_an_authenticated_principal_and_a_capable_scheme() {
    let log = Log::default();
    let mut cookie = TestScheme::new("Cookie", AuthenticationResult::NoResult, &log);
    cookie.can_sign_in = true;
    let handlers: Vec<Arc<dyn AuthenticationHandler>> =
        vec![Arc::new(cookie), Arc::new(MinimalScheme("Bearer"))];
    let service = Arc::new(AuthenticationService::new(Some("Cookie".into()), handlers));

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_instance(AuthenticationService::clone(&service));
    let mut app = builder.build();
    app.map_get(
        "/ops",
        |ctx: RequestContext, FromServices(service): FromServices<AuthenticationService>| async move {
            let user = principal("Cookie", &[("sub", "u1")]);
            let anonymous = service
                .sign_in(&ctx, AuthenticationTicket::with_principal(ClaimsPrincipal::anonymous()))
                .await
                .err()
                .expect("operation must fail")
                .to_string();
            let bearer = service
                .sign_in_with_scheme(&ctx, Some("Bearer"), AuthenticationTicket::with_principal(user.clone()))
                .await
                .err()
                .expect("operation must fail")
                .to_string();
            let bearer_out = service
                .sign_out_with_scheme(&ctx, Some("Bearer"), &AuthenticationProperties::default())
                .await
                .err()
                .expect("operation must fail")
                .to_string();
            let ok = service
                .sign_in(&ctx, AuthenticationTicket::with_principal(user))
                .await
                .unwrap();
            let relaxed = service
                .as_ref()
                .clone()
                .with_require_authenticated_sign_in(false)
                .sign_in(&ctx, AuthenticationTicket::with_principal(ClaimsPrincipal::anonymous()))
                .await
                .is_ok();
            Results::text(
                StatusCode::OK,
                format!(
                    "{}\n{}\n{}\n{}\n{}",
                    anonymous,
                    bearer,
                    bearer_out,
                    ok.headers()["x-scheme"].to_str().unwrap(),
                    relaxed
                ),
            )
        },
    )
    .unwrap();

    let body = body_text(app.handle(req("/ops")).await).await;
    let lines: Vec<_> = body.lines().collect();
    assert!(lines[0].contains("authenticated principal"), "{body}");
    assert!(
        lines[1].contains("'Bearer' does not support sign_in"),
        "{body}"
    );
    assert!(
        lines[2].contains("'Bearer' does not support sign_out"),
        "{body}"
    );
    assert_eq!(lines[3], "Cookie");
    assert_eq!(lines[4], "true");
    assert_eq!(
        *log.lock().unwrap(),
        vec!["sign_in:Cookie:Cookie", "sign_in:Cookie:Cookie"]
    );
}

#[tokio::test]
async fn browser_redirects_carry_an_escaped_return_url() {
    let calls = Arc::new(AtomicUsize::new(0));
    struct Browser(Arc<AtomicUsize>);
    impl AuthenticationHandler for Browser {
        fn name(&self) -> &str {
            "Browser"
        }
        fn is_browser_scheme(&self) -> bool {
            true
        }
        fn login_path(&self) -> &str {
            "/account/login"
        }
        fn authenticate(&self, _context: &RequestContext) -> AuthFuture<'_> {
            let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    AuthenticationResult::NoResult
                } else {
                    AuthenticationResult::success_for(
                        principal("Browser", &[("sub", "u1")]),
                        "Browser",
                    )
                }
            })
        }
    }

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(Browser(Arc::clone(&calls)), true);
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/orders", || async {
        Results::text(StatusCode::OK, "orders")
    })
    .unwrap()
    .require_role("admin");

    let challenge = app.handle(req("/orders?page=2&sort=desc")).await;
    assert_eq!(challenge.status(), StatusCode::FOUND);
    assert_eq!(
        challenge.headers()[header::LOCATION],
        "/account/login?ReturnUrl=%2Forders%3Fpage%3D2%26sort%3Ddesc"
    );

    // Authenticated but not an admin: forbid goes to the access-denied path, not to login.
    let forbid = app.handle(req("/orders")).await;
    assert_eq!(forbid.status(), StatusCode::FOUND);
    assert_eq!(
        forbid.headers()[header::LOCATION],
        "/access-denied?ReturnUrl=%2Forders"
    );
}

#[test]
fn properties_round_trip_new_fields_and_keep_parameters_in_process() {
    let issued = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let properties = AuthenticationProperties::new()
        .with_issued_utc(issued)
        .with_allow_refresh(false)
        .with_parameter("max_age", Duration::from_secs(60));
    assert_eq!(properties.issued_utc(), Some(issued));
    assert_eq!(properties.allow_refresh(), Some(false));
    assert_eq!(
        properties.parameter::<Duration>("max_age"),
        Some(&Duration::from_secs(60))
    );
    assert_eq!(properties.parameter::<String>("max_age"), None);

    let json = serde_json::to_string(&properties).unwrap();
    assert!(!json.contains("max_age"), "{json}");
    let round_trip: AuthenticationProperties = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip.issued_utc(), Some(issued));
    assert_eq!(round_trip.allow_refresh(), Some(false));
    assert!(round_trip.parameters.is_empty());

    // Clones share parameter values, so they stay equal.
    assert_eq!(properties.clone(), properties);
}

#[tokio::test]
async fn authenticate_runs_once_per_request_until_sign_in_or_sign_out() {
    let log = Log::default();
    let mut cookie = TestScheme::new(
        "Cookie",
        AuthenticationResult::success_for(principal("Cookie", &[("sub", "u1")]), "Cookie"),
        &log,
    );
    cookie.can_sign_in = true;

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(cookie, true);
    let mut app = builder.build();
    app.use_authentication();
    app.map_get(
        "/ops",
        |ctx: RequestContext, FromServices(service): FromServices<AuthenticationService>| async move {
            service.authenticate(&ctx).await;
            service.authenticate_with_scheme(&ctx, Some("cookie")).await.unwrap();
            service
                .sign_in(
                    &ctx,
                    AuthenticationTicket::with_principal(principal("Cookie", &[("sub", "u1")])),
                )
                .await
                .unwrap();
            service.authenticate(&ctx).await;
            Results::text(StatusCode::OK, "ok")
        },
    )
    .unwrap();

    let response = app.handle(req("/ops")).await;
    assert_eq!(response.status(), StatusCode::OK);
    // Middleware + two endpoint calls share one run; sign-in invalidates, so one more run.
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "authenticate:Cookie",
            "sign_in:Cookie:Cookie",
            "authenticate:Cookie"
        ]
    );

    // A new request starts with an empty cache.
    log.lock().unwrap().clear();
    app.handle(req("/ops")).await;
    assert_eq!(log.lock().unwrap()[0], "authenticate:Cookie");
}

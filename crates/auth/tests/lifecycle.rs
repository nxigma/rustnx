use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    AuthFuture, AuthResponseFuture, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, AuthenticationHandler, AuthenticationProperties, AuthenticationResult,
    AuthenticationService, AuthenticationTicket, Claim, ClaimsPrincipal, FromUser,
};
use rustnx_web::{FromServices, RequestContext, Results, WebApplication, WebResponse};

fn req(method: Method, path: &str) -> Request<Empty<bytes::Bytes>> {
    Request::builder()
        .method(method)
        .uri(path)
        .body(Empty::new())
        .unwrap()
}

async fn body_text(res: WebResponse) -> String {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[derive(Clone)]
struct DefaultHandler {
    name: &'static str,
    browser: bool,
    auth_result: AuthenticationResult,
}

impl AuthenticationHandler for DefaultHandler {
    fn name(&self) -> &str {
        self.name
    }

    fn is_browser_scheme(&self) -> bool {
        self.browser
    }

    fn authenticate(&self, _context: &RequestContext) -> AuthFuture<'_> {
        let result = self.auth_result.clone();
        Box::pin(async move { result })
    }
}

type Events = Arc<Mutex<Vec<String>>>;

struct RecordingHandler {
    name: &'static str,
    auth_result: AuthenticationResult,
    events: Events,
}

impl RecordingHandler {
    fn new(name: &'static str, auth_result: AuthenticationResult) -> (Self, Events) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                name,
                auth_result,
                events: Arc::clone(&events),
            },
            events,
        )
    }
}

fn scheme_response(name: &str) -> WebResponse {
    let mut response = Results::status(StatusCode::OK);
    response
        .headers_mut()
        .insert("x-scheme", HeaderValue::from_str(name).unwrap());
    response
}

impl AuthenticationHandler for RecordingHandler {
    fn name(&self) -> &str {
        self.name
    }

    fn authenticate(&self, _context: &RequestContext) -> AuthFuture<'_> {
        let name = self.name.to_string();
        let events = Arc::clone(&self.events);
        let result = self.auth_result.clone();
        Box::pin(async move {
            events.lock().unwrap().push(format!("authenticate:{name}"));
            result
        })
    }

    fn challenge<'a>(
        &'a self,
        _context: &'a RequestContext,
        properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let name = self.name.to_string();
        let events = Arc::clone(&self.events);
        let redirect = properties.redirect_uri.clone().unwrap_or_default();
        Box::pin(async move {
            events
                .lock()
                .unwrap()
                .push(format!("challenge:{name}:{redirect}"));
            Ok(scheme_response(&name))
        })
    }

    fn forbid<'a>(
        &'a self,
        _context: &'a RequestContext,
        _properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let name = self.name.to_string();
        let events = Arc::clone(&self.events);
        Box::pin(async move {
            events.lock().unwrap().push(format!("forbid:{name}"));
            Ok(scheme_response(&name))
        })
    }

    fn sign_in<'a>(
        &'a self,
        _context: &'a RequestContext,
        ticket: &'a AuthenticationTicket,
    ) -> AuthResponseFuture<'a> {
        let name = self.name.to_string();
        let events = Arc::clone(&self.events);
        let ticket_scheme = ticket
            .authentication_scheme
            .clone()
            .unwrap_or_else(|| "none".to_string());
        Box::pin(async move {
            events
                .lock()
                .unwrap()
                .push(format!("sign_in:{name}:{ticket_scheme}"));
            Ok(scheme_response(&name))
        })
    }

    fn sign_out<'a>(
        &'a self,
        _context: &'a RequestContext,
        _properties: &'a AuthenticationProperties,
    ) -> AuthResponseFuture<'a> {
        let name = self.name.to_string();
        let events = Arc::clone(&self.events);
        Box::pin(async move {
            events.lock().unwrap().push(format!("sign_out:{name}"));
            Ok(scheme_response(&name))
        })
    }
}

#[test]
fn authentication_properties_and_ticket_round_trip() {
    let expires = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let properties = AuthenticationProperties::new()
        .with_redirect_uri("/dashboard")
        .with_expires_utc(expires)
        .with_persistent(true)
        .with_item("returnUrl", "/settings");

    assert_eq!(properties.redirect_uri(), Some("/dashboard"));
    assert_eq!(properties.expires_utc(), Some(expires));
    assert!(properties.is_persistent());
    assert_eq!(properties.item("returnUrl"), Some("/settings"));

    let json = serde_json::to_string(&properties).unwrap();
    let round_trip: AuthenticationProperties = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip, properties);

    let principal = ClaimsPrincipal::authenticated("Test", vec![Claim::new("sub", "user-1")]);
    let ticket = AuthenticationTicket::new(principal.clone(), properties.clone(), "Test");
    assert_eq!(ticket.principal, principal);
    assert_eq!(ticket.properties, properties);
    assert_eq!(ticket.scheme(), Some("Test"));

    let mut properties = AuthenticationProperties::default();
    properties
        .set_redirect_uri("/login")
        .set_expires_utc(expires)
        .set_persistent(true)
        .set_item("k", "v");
    assert_eq!(properties.remove_item("k").as_deref(), Some("v"));
    assert_eq!(properties.item("k"), None);
}

#[tokio::test]
async fn lifecycle_operations_dispatch_to_per_operation_default_schemes() {
    let principal = ClaimsPrincipal::authenticated("Test", vec![Claim::new("sub", "user-1")]);
    let (handler_a, events_a) = RecordingHandler::new(
        "A",
        AuthenticationResult::success_for(principal.clone(), "A"),
    );
    let (handler_b, events_b) = RecordingHandler::new(
        "B",
        AuthenticationResult::success_for(principal.clone(), "B"),
    );
    *events_a.lock().unwrap() = Vec::new();
    *events_b.lock().unwrap() = Vec::new();
    let handler_principal = principal.clone();

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(handler_a, true)
        .add_scheme(handler_b, false)
        .set_default_authenticate_scheme("B")
        .set_default_challenge_scheme("B")
        .set_default_forbid_scheme("B")
        .set_default_sign_in_scheme("B")
        .set_default_sign_out_scheme("B");

    let mut app = builder.build();
    app.map_get(
        "/ops",
        move |ctx: RequestContext, FromServices(service): FromServices<AuthenticationService>| {
            let principal = handler_principal.clone();
            async move {
                let properties = AuthenticationProperties::new().with_redirect_uri("/next");
                let scheme = |response: &WebResponse| {
                    response
                        .headers()
                        .get("x-scheme")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("missing")
                        .to_string()
                };

                let default_auth = service.authenticate(&ctx).await;
                let scheme_a_auth = service
                    .authenticate_with_scheme(&ctx, Some("A"))
                    .await
                    .unwrap();
                let default_auth_again =
                    service.authenticate_with_scheme(&ctx, None).await.unwrap();

                let challenge = service.challenge(&ctx, &properties).await.unwrap();
                let challenge_a = service
                    .challenge_with_scheme(&ctx, Some("A"), &properties)
                    .await
                    .unwrap();
                let forbid = service.forbid(&ctx, &properties).await.unwrap();
                let forbid_a = service
                    .forbid_with_scheme(&ctx, Some("A"), &properties)
                    .await
                    .unwrap();
                let sign_out = service.sign_out(&ctx, &properties).await.unwrap();
                let sign_out_a = service
                    .sign_out_with_scheme(&ctx, Some("A"), &properties)
                    .await
                    .unwrap();
                let sign_in = service
                    .sign_in(
                        &ctx,
                        AuthenticationTicket::with_principal(principal.clone()),
                    )
                    .await
                    .unwrap();
                let sign_in_a = service
                    .sign_in_with_scheme(
                        &ctx,
                        Some("A"),
                        AuthenticationTicket::with_principal(principal.clone()),
                    )
                    .await
                    .unwrap();

                let result = format!(
                    "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|schemes={}",
                    matches!(default_auth, AuthenticationResult::Success(_)),
                    matches!(scheme_a_auth, AuthenticationResult::Success(_)),
                    matches!(default_auth_again, AuthenticationResult::Success(_)),
                    scheme(&challenge),
                    scheme(&challenge_a),
                    scheme(&forbid),
                    scheme(&forbid_a),
                    scheme(&sign_out),
                    scheme(&sign_out_a),
                    scheme(&sign_in),
                    scheme(&sign_in_a),
                    service.schemes().collect::<Vec<_>>().join(",")
                );
                Results::text(StatusCode::OK, result)
            }
        },
    )
    .unwrap();

    let response = app.handle(req(Method::GET, "/ops")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_text(response).await,
        "true|true|true|B|A|B|A|B|A|B|A|schemes=A,B"
    );

    // `RecordingHandler` instances each keep their own event log; merge the two logs and check
    // that every default operation selected B while explicit `Some("A")` selected A.
    let mut all_events = events_a.lock().unwrap().clone();
    all_events.extend(events_b.lock().unwrap().iter().cloned());
    assert!(all_events.contains(&"authenticate:B".to_string()));
    assert!(all_events.contains(&"authenticate:A".to_string()));
    assert!(all_events.contains(&"challenge:B:/next".to_string()));
    assert!(all_events.contains(&"challenge:A:/next".to_string()));
    assert!(all_events.contains(&"forbid:B".to_string()));
    assert!(all_events.contains(&"forbid:A".to_string()));
    assert!(all_events.contains(&"sign_out:B".to_string()));
    assert!(all_events.contains(&"sign_out:A".to_string()));
    assert!(all_events.contains(&"sign_in:B:B".to_string()));
    assert!(all_events.contains(&"sign_in:A:A".to_string()));
}

#[tokio::test]
async fn browser_scheme_challenges_redirect_and_other_schemes_return_problem_details() {
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_scheme(
        DefaultHandler {
            name: "Browser",
            browser: true,
            auth_result: AuthenticationResult::NoResult,
        },
        true,
    );
    builder.services().add_authorization();

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/secret", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap()
        .require_authorization();
    app.map_get(
        "/custom-challenge",
        |ctx: RequestContext, FromServices(service): FromServices<AuthenticationService>| async move {
            service
                .challenge_with_scheme(
                    &ctx,
                    Some("Browser"),
                    &AuthenticationProperties::new().with_redirect_uri("/custom-login"),
                )
                .await
                .unwrap()
        },
    )
    .unwrap();

    let secret = app.handle(req(Method::GET, "/secret")).await;
    assert_eq!(secret.status(), StatusCode::FOUND);
    assert_eq!(
        secret.headers()[header::LOCATION],
        "/login?ReturnUrl=%2Fsecret"
    );

    let custom = app.handle(req(Method::GET, "/custom-challenge")).await;
    assert_eq!(custom.status(), StatusCode::FOUND);
    assert_eq!(
        custom.headers()[header::LOCATION],
        "/login?ReturnUrl=%2Fcustom-login"
    );

    // A non-browser default scheme keeps the Problem Details + WWW-Authenticate response.
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_scheme(
        DefaultHandler {
            name: "Token",
            browser: false,
            auth_result: AuthenticationResult::NoResult,
        },
        true,
    );
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/secret", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap()
        .require_authorization();

    let response = app.handle(req(Method::GET, "/secret")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Token");
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/problem+json")
    );
}

#[tokio::test]
async fn browser_scheme_forbid_redirects_while_non_browser_forbid_returns_403() {
    let browser_principal = ClaimsPrincipal::authenticated(
        "Browser",
        vec![Claim::new("sub", "user-1"), Claim::new("role", "member")],
    );
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_scheme(
        DefaultHandler {
            name: "Browser",
            browser: true,
            auth_result: AuthenticationResult::success_for(browser_principal, "Browser"),
        },
        true,
    );
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/admin", || async {
        Results::text(StatusCode::OK, "admin")
    })
    .unwrap()
    .require_role("admin");

    let response = app.handle(req(Method::GET, "/admin")).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(
        response.headers()[header::LOCATION],
        "/access-denied?ReturnUrl=%2Fadmin"
    );

    let token_principal = ClaimsPrincipal::authenticated(
        "Token",
        vec![Claim::new("sub", "user-1"), Claim::new("role", "member")],
    );
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_scheme(
        DefaultHandler {
            name: "Token",
            browser: false,
            auth_result: AuthenticationResult::success_for(token_principal, "Token"),
        },
        true,
    );
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/admin", |FromUser(user): FromUser| async move {
        Results::text(
            StatusCode::OK,
            user.subject().unwrap_or("unknown").to_string(),
        )
    })
    .unwrap()
    .require_role("admin");

    let response = app.handle(req(Method::GET, "/admin")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(response.headers().get(header::WWW_AUTHENTICATE).is_none());
}

#[tokio::test]
async fn per_operation_challenge_default_drives_authorization_middleware() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(
            DefaultHandler {
                name: "Token",
                browser: false,
                auth_result: AuthenticationResult::NoResult,
            },
            true,
        )
        .add_scheme(
            DefaultHandler {
                name: "Browser",
                browser: true,
                auth_result: AuthenticationResult::NoResult,
            },
            false,
        )
        .set_default_challenge_scheme("Browser");
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/secret", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap()
        .require_authorization();

    let response = app.handle(req(Method::GET, "/secret")).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(
        response.headers()[header::LOCATION],
        "/login?ReturnUrl=%2Fsecret"
    );
}

#[test]
fn service_registration_rejects_duplicate_and_unknown_default_schemes() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(
            DefaultHandler {
                name: "Token",
                browser: false,
                auth_result: AuthenticationResult::NoResult,
            },
            false,
        )
        .add_scheme(
            DefaultHandler {
                name: "token",
                browser: false,
                auth_result: AuthenticationResult::NoResult,
            },
            false,
        );
    let err = builder
        .try_build()
        .err()
        .expect("duplicate schemes must fail resolution");
    assert!(err.to_string().contains("duplicate"));

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(
            DefaultHandler {
                name: "Token",
                browser: false,
                auth_result: AuthenticationResult::NoResult,
            },
            true,
        )
        .set_default_challenge_scheme("Missing");
    let err = builder
        .try_build()
        .err()
        .expect("unknown default scheme must fail resolution");
    assert!(err.to_string().contains("Missing"));

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_scheme(
            DefaultHandler {
                name: "Token",
                browser: false,
                auth_result: AuthenticationResult::NoResult,
            },
            false,
        )
        .set_default_scheme("Ghost");
    let err = builder
        .try_build()
        .err()
        .expect("unknown overall default scheme must fail resolution");
    assert!(err.to_string().contains("Ghost"));
}

//! CSRF with cookie authentication: tokens bound to the signed-in user, rotated on sign-in and
//! sign-out, and stable across sliding renewals of the authentication cookie.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::{BodyExt, Full};
use rustnx_auth::{
    AntiforgeryAuthExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, AuthenticationContextExt, AuthenticationProperties, Claim,
    ClaimsPrincipal, antiforgery_user_binding,
};
use rustnx_web::{
    Antiforgery, AntiforgeryServiceCollectionExt, DataProtectionServiceCollectionExt, FromServices,
    RequestContext, Results, WebApplication, WebResponse,
};
use serde_json::Value;

const DAY: u64 = 86_400;
const AF_COOKIE: &str = "RustNX.Antiforgery";
const AUTH_COOKIE: &str = ".RustNX.Cookies";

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

/// A browser-like cookie jar plus the last request token the server handed out.
#[derive(Default)]
struct Browser {
    cookies: Vec<(String, String)>,
    token: String,
}

impl Browser {
    fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn absorb(&mut self, response: &WebResponse) {
        for set_cookie in response.headers().get_all(header::SET_COOKIE) {
            let set_cookie = set_cookie.to_str().unwrap();
            let (name, value) = set_cookie
                .split(';')
                .next()
                .unwrap()
                .split_once('=')
                .unwrap();
            self.cookies.retain(|(n, _)| n != name);
            if !set_cookie.contains("Max-Age=0") {
                self.cookies.push((name.to_string(), value.to_string()));
            }
        }
    }

    async fn send(&mut self, app: &WebApplication, method: &str, path: &str) -> WebResponse {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, self.cookie_header())
            .header("X-CSRF-Token", &self.token)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let response = app.handle(request).await;
        self.absorb(&response);
        response
    }

    /// Sends the request and, if the body is a token set, keeps its request token.
    async fn send_json(&mut self, app: &WebApplication, method: &str, path: &str) -> StatusCode {
        let response = self.send(app, method, path).await;
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        if let Ok(body) = serde_json::from_slice::<Value>(&bytes)
            && let Some(token) = body["request_token"].as_str()
        {
            self.token = token.to_string();
        }
        status
    }
}

fn app(clock: &TestClock, rotate: bool) -> WebApplication {
    let mut builder = WebApplication::builder();
    builder.services().add_data_protection(|_| {}).unwrap();
    let clock = clock.clone();
    builder
        .services()
        .add_authentication()
        .add_cookie_authentication(move |o| {
            o.with_clock(move || clock.now());
        })
        .set_rotate_antiforgery(rotate);
    builder.services().add_authorization();
    builder
        .services()
        .add_antiforgery(|af| {
            af.with_data_protection().bind_to_authenticated_user();
        })
        .unwrap();

    let mut app = builder.build();
    app.use_authentication();
    app.use_antiforgery();
    app.use_authorization();

    app.map_get(
        "/antiforgery",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            Results::json(StatusCode::OK, &af.get_and_store_tokens(&ctx).unwrap())
        },
    )
    .unwrap();
    // Login is itself protected (login CSRF): it needs the anonymous token.
    app.map_post(
        "/login",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            let user = ctx
                .query()
                .and_then(|q| q.strip_prefix("user="))
                .unwrap_or("alice")
                .to_string();
            ctx.sign_in(
                ClaimsPrincipal::authenticated("Cookies", vec![Claim::new("sub", user)]),
                AuthenticationProperties::new(),
            )
            .await
            .unwrap();
            // The rotation during sign-in already issued tokens for the new user.
            match af.issued_tokens(&ctx) {
                Some(tokens) => Results::json(StatusCode::OK, &tokens),
                None => Ok(Results::text(StatusCode::OK, "no rotation")),
            }
        },
    )
    .unwrap();
    app.map_post(
        "/logout",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            ctx.sign_out(&AuthenticationProperties::new())
                .await
                .unwrap();
            Results::json(StatusCode::OK, &af.get_and_store_tokens(&ctx).unwrap())
        },
    )
    .unwrap();
    app.map_post("/items", || async {
        Results::text(StatusCode::OK, "created")
    })
    .unwrap()
    .require_authorization();
    app
}

#[tokio::test]
async fn sign_in_rotates_tokens_and_binds_them_to_the_user() {
    let clock = TestClock::new();
    let app = app(&clock, true);
    let mut browser = Browser::default();

    // Anonymous token, then login with it.
    assert_eq!(
        browser.send_json(&app, "GET", "/antiforgery").await,
        StatusCode::OK
    );
    let anonymous_cookie = browser.cookie(AF_COOKIE).unwrap().to_string();
    let anonymous_token = browser.token.clone();
    assert_eq!(
        browser.send_json(&app, "POST", "/login").await,
        StatusCode::OK
    );

    // Sign-in issued a new antiforgery cookie and a token for alice.
    assert_ne!(browser.cookie(AF_COOKIE).unwrap(), anonymous_cookie);
    assert_ne!(browser.token, anonymous_token);
    assert!(browser.cookie(AUTH_COOKIE).is_some());
    assert_eq!(
        browser.send(&app, "POST", "/items").await.status(),
        StatusCode::OK
    );

    // The pre-login token is dead, even with the pre-login antiforgery cookie.
    let mut replay = Browser {
        cookies: vec![
            (AF_COOKIE.into(), anonymous_cookie),
            (
                AUTH_COOKIE.into(),
                browser.cookie(AUTH_COOKIE).unwrap().into(),
            ),
        ],
        token: anonymous_token,
    };
    assert_eq!(
        replay.send(&app, "POST", "/items").await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn tokens_survive_sliding_renewal_but_not_a_different_user() {
    let clock = TestClock::new();
    let app = app(&clock, true);
    let mut alice = Browser::default();
    alice.send_json(&app, "GET", "/antiforgery").await;
    alice.send_json(&app, "POST", "/login?user=alice").await;
    let auth_before = alice.cookie(AUTH_COOKIE).unwrap().to_string();

    // Past half the lifetime the auth cookie is renewed (its bytes change); the token holds.
    clock.advance(8 * DAY);
    assert_eq!(
        alice.send(&app, "POST", "/items").await.status(),
        StatusCode::OK
    );
    assert_ne!(alice.cookie(AUTH_COOKIE).unwrap(), auth_before);
    assert_eq!(
        alice.send(&app, "POST", "/items").await.status(),
        StatusCode::OK
    );

    // Bob signs in from the same browser profile: alice's token is no longer valid for him.
    let mut bob = Browser::default();
    bob.send_json(&app, "GET", "/antiforgery").await;
    bob.send_json(&app, "POST", "/login?user=bob").await;
    let mut mixed = Browser {
        cookies: vec![
            (AF_COOKIE.into(), alice.cookie(AF_COOKIE).unwrap().into()),
            (AUTH_COOKIE.into(), bob.cookie(AUTH_COOKIE).unwrap().into()),
        ],
        token: alice.token.clone(),
    };
    assert_eq!(
        mixed.send(&app, "POST", "/items").await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn sign_out_rotates_back_to_an_anonymous_token() {
    let clock = TestClock::new();
    let app = app(&clock, true);
    let mut browser = Browser::default();
    browser.send_json(&app, "GET", "/antiforgery").await;
    browser.send_json(&app, "POST", "/login").await;
    let signed_in_cookie = browser.cookie(AF_COOKIE).unwrap().to_string();
    let signed_in_token = browser.token.clone();

    assert_eq!(
        browser.send_json(&app, "POST", "/logout").await,
        StatusCode::OK
    );
    assert!(browser.cookie(AUTH_COOKIE).is_none());
    assert_ne!(browser.cookie(AF_COOKIE).unwrap(), signed_in_cookie);

    // The post-logout token works for anonymous requests (logging in again).
    assert_eq!(
        browser.send_json(&app, "POST", "/login").await,
        StatusCode::OK
    );

    // The signed-in token from before logout cannot be replayed with the old cookie.
    let mut replay = Browser {
        cookies: vec![(AF_COOKIE.into(), signed_in_cookie)],
        token: signed_in_token,
    };
    assert_eq!(
        replay.send(&app, "POST", "/login").await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn rotation_can_be_turned_off() {
    let clock = TestClock::new();
    let app = app(&clock, false);
    let mut browser = Browser::default();
    browser.send_json(&app, "GET", "/antiforgery").await;
    let before = browser.cookie(AF_COOKIE).unwrap().to_string();

    let response = browser.send(&app, "POST", "/login").await;
    let antiforgery_cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|c| c.to_str().unwrap().starts_with(AF_COOKIE))
        .count();
    assert_eq!(antiforgery_cookies, 0);
    assert_eq!(browser.cookie(AF_COOKIE).unwrap(), before);
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "no rotation"
    );
}

#[test]
fn user_binding_uses_the_unique_identifier_or_all_claims() {
    assert_eq!(
        antiforgery_user_binding(&ClaimsPrincipal::anonymous()),
        None
    );

    let alice = ClaimsPrincipal::authenticated(
        "Cookies",
        vec![Claim::new("name", "Alice"), Claim::new("sub", "u1")],
    );
    let renamed = ClaimsPrincipal::authenticated(
        "Cookies",
        vec![Claim::new("name", "Alice Smith"), Claim::new("sub", "u1")],
    );
    // Only the identifier matters, not other claims.
    assert_eq!(
        antiforgery_user_binding(&alice),
        antiforgery_user_binding(&renamed)
    );
    assert_eq!(
        antiforgery_user_binding(&alice).unwrap(),
        "Cookies\nsub\nu1"
    );

    // Same subject from another scheme is a different binding.
    let bearer = ClaimsPrincipal::authenticated("Bearer", vec![Claim::new("sub", "u1")]);
    assert_ne!(
        antiforgery_user_binding(&alice),
        antiforgery_user_binding(&bearer)
    );

    // Without an identifier claim, every claim counts, in a stable order.
    let a = ClaimsPrincipal::authenticated(
        "Cookies",
        vec![Claim::new("email", "a@x"), Claim::new("role", "r")],
    );
    let b = ClaimsPrincipal::authenticated(
        "Cookies",
        vec![Claim::new("role", "r"), Claim::new("email", "a@x")],
    );
    assert_eq!(antiforgery_user_binding(&a), antiforgery_user_binding(&b));
    assert_eq!(
        antiforgery_user_binding(&a).unwrap(),
        "Cookies\nemail=a@x\nrole=r"
    );
}

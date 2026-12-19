//! Cookie authentication: sign-in/out, ticket protection, expiry, sliding renewal, cookie
//! attributes, browser redirects, and option validation.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
    AuthenticationContextExt, AuthenticationProperties, Claim, ClaimsPrincipal,
    CookieAuthenticationOptions, FromUser,
};
use rustnx_web::{
    DataProtectionProvider, DataProtectionServiceCollectionExt, InMemoryKeyStore, KeyStore,
    RequestContext, Results, SameSite, WebApplication, WebResponse,
};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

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

fn get(path: &str, cookie: Option<&str>) -> Request<Empty<bytes::Bytes>> {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    builder.body(Empty::new()).unwrap()
}

async fn body_text(res: WebResponse) -> String {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn set_cookies(response: &WebResponse) -> Vec<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().to_string())
        .collect()
}

/// `name=value` part of the single `Set-Cookie` header, ready to send back as `Cookie`.
fn cookie_pair(response: &WebResponse) -> String {
    let cookies = set_cookies(response);
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    cookies[0].split(';').next().unwrap().to_string()
}

struct Setup {
    clock: TestClock,
    store: Arc<dyn KeyStore>,
    scheme: &'static str,
    configure: fn(&mut CookieAuthenticationOptions),
}

impl Setup {
    fn new() -> Self {
        Self {
            clock: TestClock::new(),
            store: Arc::new(InMemoryKeyStore::new()),
            scheme: "Cookies",
            configure: |_| {},
        }
    }

    fn build(&self) -> WebApplication {
        let mut builder = WebApplication::builder();
        let store = Arc::clone(&self.store);
        let key_clock = self.clock.clone();
        builder
            .services()
            .add_data_protection(move |o| {
                o.with_shared_key_store(store)
                    .with_clock(move || key_clock.now());
            })
            .unwrap();
        let clock = self.clock.clone();
        let scheme = self.scheme;
        let configure = self.configure;
        builder
            .services()
            .add_authentication()
            .add_cookie_authentication(move |o| {
                o.with_scheme_name(scheme).with_clock(move || clock.now());
                configure(o);
            });
        builder.services().add_authorization();

        let mut app = builder.build();
        app.use_authentication();
        app.use_authorization();
        app.map_get("/login", |ctx: RequestContext| async move {
            let persistent = ctx.query().is_some_and(|q| q.contains("persistent"));
            let refresh = !ctx.query().is_some_and(|q| q.contains("norefresh"));
            let mut properties = AuthenticationProperties::new().with_persistent(persistent);
            if !refresh {
                properties.set_allow_refresh(false);
            }
            let user = ClaimsPrincipal::authenticated(
                "Cookies",
                vec![Claim::new("sub", "u1"), Claim::new("role", "member")],
            );
            ctx.sign_in(user, properties).await.unwrap();
            Results::text(StatusCode::OK, "signed in")
        })
        .unwrap()
        .allow_anonymous();
        app.map_get("/logout", |ctx: RequestContext| async move {
            ctx.sign_out(&AuthenticationProperties::new().with_redirect_uri("/"))
                .await
                .unwrap()
        })
        .unwrap();
        app.map_get("/me", |FromUser(user): FromUser| async move {
            Results::text(
                StatusCode::OK,
                user.subject().unwrap_or("anonymous").to_string(),
            )
        })
        .unwrap()
        .require_authorization();
        app.map_get("/admin", || async {
            Results::text(StatusCode::OK, "admin")
        })
        .unwrap()
        .require_role("admin");
        app
    }
}

#[tokio::test]
async fn sign_in_writes_a_protected_cookie_that_authenticates_later_requests() {
    let app = Setup::new().build();

    let login = app.handle(get("/login", None)).await;
    assert_eq!(login.status(), StatusCode::OK);
    let set_cookie = set_cookies(&login).remove(0);
    assert!(set_cookie.starts_with(".RustNX.Cookies="), "{set_cookie}");
    for attribute in ["Path=/", "HttpOnly", "SameSite=Lax", "Secure"] {
        assert!(set_cookie.contains(attribute), "{attribute}: {set_cookie}");
    }
    // A session cookie: no Max-Age unless the ticket is persistent.
    assert!(!set_cookie.contains("Max-Age"), "{set_cookie}");
    // The ticket is encrypted: no claim value is readable in the cookie. Only a long value is
    // checked: a short one such as "u1" appears by chance in ~7% of random base64url cookies.
    assert!(!set_cookie.contains("member"), "{set_cookie}");
    assert_eq!(body_text(login).await, "signed in");

    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let me = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(me.status(), StatusCode::OK);
    assert_eq!(body_text(me).await, "u1");
}

#[tokio::test]
async fn persistent_tickets_set_max_age_from_their_expiry() {
    let app = Setup::new().build();
    let login = app.handle(get("/login?persistent", None)).await;
    let set_cookie = set_cookies(&login).remove(0);
    assert!(
        set_cookie.contains(&format!("Max-Age={}", 14 * DAY)),
        "{set_cookie}"
    );
}

#[tokio::test]
async fn unauthenticated_and_forbidden_browser_requests_redirect() {
    let app = Setup::new().build();

    let anonymous = app.handle(get("/me?tab=1", None)).await;
    assert_eq!(anonymous.status(), StatusCode::FOUND);
    assert_eq!(
        anonymous.headers()[header::LOCATION],
        "/login?ReturnUrl=%2Fme%3Ftab%3D1"
    );

    let cookie = cookie_pair(&app.handle(get("/login", None)).await);
    let forbidden = app.handle(get("/admin", Some(&cookie))).await;
    assert_eq!(forbidden.status(), StatusCode::FOUND);
    assert_eq!(
        forbidden.headers()[header::LOCATION],
        "/access-denied?ReturnUrl=%2Fadmin"
    );
}

#[tokio::test]
async fn tampered_or_foreign_cookies_are_rejected() {
    let setup = Setup::new();
    let app = setup.build();
    let cookie = cookie_pair(&app.handle(get("/login", None)).await);
    let (name, value) = cookie.split_once('=').unwrap();

    // Flip one character of the protected payload.
    let mut bytes = value.as_bytes().to_vec();
    let mid = bytes.len() / 2;
    bytes[mid] = if bytes[mid] == b'A' { b'B' } else { b'A' };
    let tampered = format!("{name}={}", String::from_utf8(bytes).unwrap());
    let response = app.handle(get("/me", Some(&tampered))).await;
    assert_eq!(response.status(), StatusCode::FOUND);

    // Garbage and empty values.
    for bad in [format!("{name}=not-a-ticket"), format!("{name}=")] {
        let response = app.handle(get("/me", Some(&bad))).await;
        assert_eq!(response.status(), StatusCode::FOUND, "{bad}");
    }

    // Another app with its own keys cannot read the cookie.
    let other_keys = Setup::new().build();
    let response = other_keys.handle(get("/me", Some(&cookie))).await;
    assert_eq!(response.status(), StatusCode::FOUND);

    // Same keys, different scheme: the purpose chain isolates the payload.
    let mut other_scheme = Setup::new();
    other_scheme.store = Arc::clone(&setup.store);
    other_scheme.scheme = "Partner";
    let other_scheme = other_scheme.build();
    let response = other_scheme.handle(get("/me", Some(&cookie))).await;
    assert_eq!(response.status(), StatusCode::FOUND);

    // Same keys, same scheme: accepted (keys are shared, e.g. across instances).
    let mut same = Setup::new();
    same.store = Arc::clone(&setup.store);
    let same = same.build();
    let response = same.handle(get("/me", Some(&cookie))).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn expired_tickets_are_rejected() {
    let setup = Setup::new();
    let app = setup.build();
    let cookie = cookie_pair(&app.handle(get("/login", None)).await);

    setup.clock.advance(14 * DAY + 1);
    let response = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert!(set_cookies(&response).is_empty());
}

#[tokio::test]
async fn key_rotation_keeps_sessions_and_revocation_ends_them() {
    let setup = Setup::new();
    let app = setup.build();
    let provider = app.services().get::<DataProtectionProvider>().unwrap();
    let me = |cookie: String| {
        let app = &app;
        async move { app.handle(get("/me", Some(&cookie))).await.status() }
    };

    let old_cookie = cookie_pair(&app.handle(get("/login", None)).await);
    let old_key = provider.default_key().unwrap();

    // A new key becomes the default: new cookies use it, existing ones keep working. (Keys
    // activated in the same second tie-break on their random id, so let a second pass.)
    setup.clock.advance(1);
    let new_key = provider.create_key(setup.clock.now()).unwrap();
    assert_eq!(provider.default_key().unwrap().id(), new_key.id());
    let new_cookie = cookie_pair(&app.handle(get("/login", None)).await);
    assert_ne!(new_cookie, old_cookie);
    assert_eq!(me(old_cookie.clone()).await, StatusCode::OK);
    assert_eq!(me(new_cookie.clone()).await, StatusCode::OK);

    // Revoking the old key (for example after a leak) signs its sessions out, and only those.
    provider.revoke_key(&old_key.id()).unwrap();
    assert_eq!(me(old_cookie).await, StatusCode::FOUND);
    assert_eq!(me(new_cookie.clone()).await, StatusCode::OK);

    // Revoking everything signs everyone out; signing in again works with a fresh key.
    provider.revoke_all_keys().unwrap();
    assert_eq!(me(new_cookie).await, StatusCode::FOUND);
    let fresh = cookie_pair(&app.handle(get("/login", None)).await);
    assert_eq!(me(fresh).await, StatusCode::OK);
}

#[tokio::test]
async fn sliding_expiration_renews_after_half_the_lifetime() {
    let setup = Setup::new();
    let app = setup.build();
    let cookie = cookie_pair(&app.handle(get("/login", None)).await);

    // Before half the lifetime: no renewal.
    setup.clock.advance(6 * DAY);
    let early = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(early.status(), StatusCode::OK);
    assert!(set_cookies(&early).is_empty());

    // After half: the cookie is re-issued with a fresh lifetime.
    setup.clock.advance(2 * DAY);
    let late = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(late.status(), StatusCode::OK);
    let renewed = cookie_pair(&late);
    assert_ne!(renewed, cookie);

    // The old cookie dies at its original expiry; the renewed one lives on.
    setup.clock.advance(7 * DAY);
    let old = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(old.status(), StatusCode::FOUND);
    let fresh = app.handle(get("/me", Some(&renewed))).await;
    assert_eq!(fresh.status(), StatusCode::OK);
}

#[tokio::test]
async fn sliding_expiration_respects_allow_refresh_and_the_option() {
    let setup = Setup::new();
    let app = setup.build();
    let cookie = cookie_pair(&app.handle(get("/login?norefresh", None)).await);
    setup.clock.advance(8 * DAY);
    let response = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(set_cookies(&response).is_empty());

    let mut setup = Setup::new();
    setup.configure = |o| {
        o.with_sliding_expiration(false);
    };
    let app = setup.build();
    let cookie = cookie_pair(&app.handle(get("/login", None)).await);
    setup.clock.advance(8 * DAY);
    let response = app.handle(get("/me", Some(&cookie))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(set_cookies(&response).is_empty());
}

#[tokio::test]
async fn sign_out_deletes_the_cookie_even_when_a_renewal_was_pending() {
    let setup = Setup::new();
    let app = setup.build();
    let cookie = cookie_pair(&app.handle(get("/login", None)).await);

    // Past half the lifetime, authentication schedules a renewal; sign-out must win.
    setup.clock.advance(8 * DAY);
    let logout = app.handle(get("/logout", Some(&cookie))).await;
    assert_eq!(logout.status(), StatusCode::FOUND);
    assert_eq!(logout.headers()[header::LOCATION], "/");
    let cookies = set_cookies(&logout);
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    assert!(
        cookies[0].starts_with(".RustNX.Cookies=;"),
        "{}",
        cookies[0]
    );
    assert!(cookies[0].contains("Max-Age=0"), "{}", cookies[0]);
}

#[tokio::test]
async fn oversized_tickets_fail_when_chunking_is_disabled() {
    let mut setup = Setup::new();
    setup.configure = |o| {
        o.with_chunk_size(None);
    };
    let mut app = setup.build();
    app.map_get("/big", |ctx: RequestContext| async move {
        let claims = (0..200)
            .map(|i| Claim::new(format!("claim-{i}"), "x".repeat(32)))
            .collect();
        let error = ctx
            .sign_in(
                ClaimsPrincipal::authenticated("Cookies", claims),
                AuthenticationProperties::new(),
            )
            .await
            .err()
            .expect("oversized ticket must fail");
        Results::text(StatusCode::OK, error.to_string())
    })
    .unwrap()
    .allow_anonymous();

    let response = app.handle(get("/big", None)).await;
    assert!(set_cookies(&response).is_empty());
    assert!(body_text(response).await.contains("4096-byte"));
}

#[test]
fn invalid_cookie_options_and_missing_data_protection_fail_the_build() {
    fn build_error(configure: fn(&mut CookieAuthenticationOptions)) -> String {
        let mut builder = WebApplication::builder();
        builder.services().add_data_protection(|_| {}).unwrap();
        builder
            .services()
            .add_authentication()
            .add_cookie_authentication(configure);
        builder
            .try_build()
            .err()
            .expect("build must fail")
            .to_string()
    }

    assert!(
        build_error(|o| {
            o.with_cookie_name("__Host-auth");
            o.cookie.domain = Some("example.com".into());
        })
        .contains("__Host-")
    );
    assert!(
        build_error(|o| {
            o.with_cookie_name("__Secure-auth");
            o.cookie.secure = false;
        })
        .contains("__Secure-")
    );
    assert!(
        build_error(|o| {
            o.cookie.same_site = Some(SameSite::None);
            o.cookie.secure = false;
        })
        .contains("SameSite=None")
    );
    assert!(
        build_error(|o| {
            o.with_cookie_name("bad name");
        })
        .contains("cookie token")
    );
    assert!(
        build_error(|o| {
            o.with_login_path("https://evil.example/login");
        })
        .contains("local path")
    );
    assert!(
        build_error(|o| {
            o.with_expire_time_span(Duration::ZERO);
        })
        .contains("greater than zero")
    );

    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_cookie_authentication(|_| {});
    let error = builder
        .try_build()
        .err()
        .expect("build must fail")
        .to_string();
    assert!(error.contains("add_data_protection"), "{error}");

    // A valid __Host- cookie builds.
    let mut builder = WebApplication::builder();
    builder.services().add_data_protection(|_| {}).unwrap();
    builder
        .services()
        .add_authentication()
        .add_cookie_authentication(|o| {
            o.with_cookie_name("__Host-auth");
        });
    assert!(builder.try_build().is_ok());
}

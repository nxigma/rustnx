//! Cookie authentication, part B: chunking, local-only return URLs, AJAX challenges, and the
//! validate-principal / signing-in / redirect events.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
    AuthenticationContextExt, AuthenticationProperties, Claim, ClaimsPrincipal,
    CookieAuthenticationOptions, FromUser, is_local_url,
};
use rustnx_web::{
    DataProtectionServiceCollectionExt, RequestContext, Results, WebApplication, WebResponse,
};

const DAY: u64 = 86_400;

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

fn get(path: &str, headers: &[(&str, &str)]) -> Request<Empty<bytes::Bytes>> {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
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

/// All `name=value` pairs from `Set-Cookie`, joined into one `Cookie` header.
fn cookie_header(response: &WebResponse) -> String {
    set_cookies(response)
        .iter()
        .map(|c| c.split(';').next().unwrap().to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

fn location(response: &WebResponse) -> &str {
    response.headers()[header::LOCATION].to_str().unwrap()
}

fn member(extra_claims: usize) -> ClaimsPrincipal {
    let mut claims = vec![Claim::new("sub", "u1"), Claim::new("role", "member")];
    claims.extend((0..extra_claims).map(|i| Claim::new(format!("claim-{i}"), "x".repeat(40))));
    ClaimsPrincipal::authenticated("Cookies", claims)
}

fn app(
    clock: &TestClock,
    configure: impl FnOnce(&mut CookieAuthenticationOptions) + Send + 'static,
) -> WebApplication {
    let mut builder = WebApplication::builder();
    builder.services().add_data_protection(|_| {}).unwrap();
    let clock = clock.clone();
    builder
        .services()
        .add_authentication()
        .add_cookie_authentication(move |o| {
            o.with_clock(move || clock.now());
            configure(o);
        });
    builder.services().add_authorization();

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/login", |ctx: RequestContext| async move {
        let big = ctx.query().is_some_and(|q| q.contains("big"));
        ctx.sign_in(
            member(if big { 200 } else { 0 }),
            AuthenticationProperties::new(),
        )
        .await
        .unwrap()
    })
    .unwrap()
    .allow_anonymous();
    app.map_get("/signin-to", |ctx: RequestContext| async move {
        let target = ctx.query().unwrap_or_default().to_string();
        ctx.sign_in(
            member(0),
            AuthenticationProperties::new().with_redirect_uri(target),
        )
        .await
        .unwrap()
    })
    .unwrap()
    .allow_anonymous();
    app.map_get("/logout", |ctx: RequestContext| async move {
        ctx.sign_out(&AuthenticationProperties::new())
            .await
            .unwrap()
    })
    .unwrap()
    .allow_anonymous();
    app.map_get("/me", |FromUser(user): FromUser| async move {
        let claims = user
            .claims
            .iter()
            .map(|c| c.claim_type.as_str())
            .filter(|t| !t.starts_with("claim-"))
            .collect::<Vec<_>>()
            .join(",");
        Results::text(
            StatusCode::OK,
            format!(
                "{}|{}|{}",
                user.subject().unwrap_or("-"),
                claims,
                user.claims.len()
            ),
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

#[tokio::test]
async fn large_tickets_are_chunked_and_reassembled() {
    let clock = TestClock::new();
    let app = app(&clock, |_| {});

    let login = app.handle(get("/login?big", &[])).await;
    let cookies = set_cookies(&login);
    assert!(cookies.len() >= 3, "{cookies:?}");
    let count = cookies.len() - 1;
    assert!(
        cookies[0].starts_with(&format!(".RustNX.Cookies=chunks-{count};")),
        "{}",
        cookies[0]
    );
    for (index, cookie) in cookies[1..].iter().enumerate() {
        assert!(cookie.starts_with(&format!(".RustNX.CookiesC{}=", index + 1)));
        let pair = cookie.split(';').next().unwrap();
        assert!(
            pair.len() <= 4050,
            "chunk {} is {} bytes",
            index + 1,
            pair.len()
        );
        assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"));
    }

    let header = cookie_header(&login);
    let me = app.handle(get("/me", &[("cookie", &header)])).await;
    assert_eq!(me.status(), StatusCode::OK);
    assert_eq!(body_text(me).await, "u1|sub,role|202");
}

#[tokio::test]
async fn missing_tampered_or_bogus_chunks_read_as_anonymous() {
    let clock = TestClock::new();
    let app = app(&clock, |_| {});
    let login = app.handle(get("/login?big", &[])).await;
    let pairs: Vec<String> = set_cookies(&login)
        .iter()
        .map(|c| c.split(';').next().unwrap().to_string())
        .collect();

    // Drop the last chunk.
    let missing = pairs[..pairs.len() - 1].join("; ");
    let response = app.handle(get("/me", &[("cookie", &missing)])).await;
    assert_eq!(response.status(), StatusCode::FOUND);

    // Corrupt one chunk.
    let mut corrupted = pairs.clone();
    let chunk = corrupted[1].clone();
    let (name, value) = chunk.split_once('=').unwrap();
    let mut bytes = value.as_bytes().to_vec();
    bytes[10] = if bytes[10] == b'A' { b'B' } else { b'A' };
    corrupted[1] = format!("{name}={}", String::from_utf8(bytes).unwrap());
    let response = app
        .handle(get("/me", &[("cookie", &corrupted.join("; "))]))
        .await;
    assert_eq!(response.status(), StatusCode::FOUND);

    // Implausible chunk counts.
    for count in ["chunks-0", "chunks-9999", "chunks-abc"] {
        let mut bogus = pairs.clone();
        bogus[0] = format!(".RustNX.Cookies={count}");
        let response = app
            .handle(get("/me", &[("cookie", &bogus.join("; "))]))
            .await;
        assert_eq!(response.status(), StatusCode::FOUND, "{count}");
    }
}

#[tokio::test]
async fn smaller_cookies_and_sign_out_delete_leftover_chunks() {
    let clock = TestClock::new();
    let app = app(&clock, |_| {});
    let big = cookie_header(&app.handle(get("/login?big", &[])).await);
    // The base cookie plus N chunk cookies.
    let chunks = big.split("; ").count() - 1;

    // Signing in with a small ticket replaces the base cookie and expires every old chunk.
    let small = app.handle(get("/login", &[("cookie", &big)])).await;
    let cookies = set_cookies(&small);
    assert_eq!(cookies.len(), 1 + chunks, "{cookies:?}");
    assert!(!cookies[0].contains("chunks-"));
    for cookie in &cookies[1..] {
        assert!(cookie.contains("Max-Age=0"), "{cookie}");
    }

    // Signing out expires the base cookie and every chunk.
    let logout = app.handle(get("/logout", &[("cookie", &big)])).await;
    let cookies = set_cookies(&logout);
    assert_eq!(cookies.len(), 1 + chunks, "{cookies:?}");
    assert!(cookies.iter().all(|c| c.contains("Max-Age=0")));
}

#[tokio::test]
async fn sign_in_and_sign_out_only_redirect_to_local_return_urls() {
    let clock = TestClock::new();
    let app = app(&clock, |_| {});

    let ok = app
        .handle(get("/login?ReturnUrl=%2Forders%3Fpage%3D2", &[]))
        .await;
    assert_eq!(ok.status(), StatusCode::FOUND);
    assert_eq!(location(&ok), "/orders?page=2");
    assert_eq!(set_cookies(&ok).len(), 1);

    for evil in [
        "https%3A%2F%2Fevil.example",
        "%2F%2Fevil.example",
        "%2F%5Cevil.example",
        "%2F%09%2Fevil.example",
        "javascript%3Aalert(1)",
        "evil.example",
    ] {
        let response = app
            .handle(get(&format!("/login?ReturnUrl={evil}"), &[]))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{evil}");
        assert!(response.headers().get(header::LOCATION).is_none(), "{evil}");
        // The user is still signed in; only the redirect is dropped.
        assert_eq!(set_cookies(&response).len(), 1, "{evil}");
    }

    // An explicit redirect_uri must be local too.
    let local = app.handle(get("/signin-to?/home", &[])).await;
    assert_eq!(location(&local), "/home");
    let absolute = app
        .handle(get("/signin-to?https://evil.example", &[]))
        .await;
    assert_eq!(absolute.status(), StatusCode::OK);

    // The ReturnUrl query is only honoured on the login and logout paths.
    let logout = app.handle(get("/logout?ReturnUrl=%2Fbye", &[])).await;
    assert_eq!(location(&logout), "/bye");
    let logout = app
        .handle(get("/logout?ReturnUrl=%2F%2Fevil.example", &[]))
        .await;
    assert_eq!(logout.status(), StatusCode::OK);
    let elsewhere = app.handle(get("/signin-to?ReturnUrl=%2Forders", &[])).await;
    assert_eq!(elsewhere.status(), StatusCode::OK);
}

#[test]
fn is_local_url_matches_aspnet_core() {
    for local in ["/", "/orders", "/a?b=c#d", "/a//b"] {
        assert!(is_local_url(local), "{local}");
    }
    for remote in [
        "",
        "//evil.example",
        "/\\evil.example",
        "https://evil.example",
        "evil.example",
        "/\t/evil.example",
        "/\r\n",
        "~/orders",
    ] {
        assert!(!is_local_url(remote), "{remote:?}");
    }
}

#[tokio::test]
async fn ajax_requests_get_status_codes_instead_of_redirects() {
    let clock = TestClock::new();
    let app = app(&clock, |_| {});
    let ajax = [("x-requested-with", "XMLHttpRequest")];

    let challenge = app.handle(get("/me", &ajax)).await;
    assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(location(&challenge), "/login?ReturnUrl=%2Fme");

    let by_query = app
        .handle(get("/me?X-Requested-With=XMLHttpRequest", &[]))
        .await;
    assert_eq!(by_query.status(), StatusCode::UNAUTHORIZED);

    let cookie = cookie_header(&app.handle(get("/login", &[])).await);
    let forbid = app
        .handle(get("/admin", &[ajax[0], ("cookie", &cookie)]))
        .await;
    assert_eq!(forbid.status(), StatusCode::FORBIDDEN);
    assert_eq!(location(&forbid), "/access-denied?ReturnUrl=%2Fadmin");

    let browser = app.handle(get("/me", &[])).await;
    assert_eq!(browser.status(), StatusCode::FOUND);
}

#[tokio::test]
async fn redirect_events_replace_the_default_responses() {
    let clock = TestClock::new();
    let app = app(&clock, |o| {
        o.events
            .on_redirect_to_login(|ctx, location| {
                if ctx.path().starts_with("/api") || ctx.path() == "/me" {
                    let mut response = Results::status(StatusCode::UNAUTHORIZED);
                    response
                        .headers_mut()
                        .insert("x-login", location.parse().unwrap());
                    response
                } else {
                    Results::status(StatusCode::FOUND)
                }
            })
            .on_redirect_to_access_denied(|_, _| Results::status(StatusCode::FORBIDDEN));
    });

    let challenge = app.handle(get("/me", &[])).await;
    assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(challenge.headers()["x-login"], "/login?ReturnUrl=%2Fme");

    let cookie = cookie_header(&app.handle(get("/login", &[])).await);
    let forbid = app.handle(get("/admin", &[("cookie", &cookie)])).await;
    assert_eq!(forbid.status(), StatusCode::FORBIDDEN);
    assert!(forbid.headers().get(header::LOCATION).is_none());
}

#[tokio::test]
async fn validate_principal_can_reject_and_delete_the_cookie() {
    let clock = TestClock::new();
    let app = app(&clock, |o| {
        o.events.on_validate_principal(|mut ctx| async move {
            if ctx.request.headers().contains_key("x-revoked") {
                ctx.reject_principal();
            }
            ctx
        });
    });
    let cookie = cookie_header(&app.handle(get("/login", &[])).await);

    let ok = app.handle(get("/me", &[("cookie", &cookie)])).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert!(set_cookies(&ok).is_empty());

    let revoked = app
        .handle(get("/me", &[("cookie", &cookie), ("x-revoked", "1")]))
        .await;
    assert_eq!(revoked.status(), StatusCode::FOUND);
    let cookies = set_cookies(&revoked);
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    assert!(cookies[0].starts_with(".RustNX.Cookies=;") && cookies[0].contains("Max-Age=0"));
}

#[tokio::test]
async fn validate_principal_can_replace_the_principal_and_renew_the_cookie() {
    let clock = TestClock::new();
    let app = app(&clock, |o| {
        o.events.on_validate_principal(|mut ctx| async move {
            let renew = ctx.request.headers().contains_key("x-renew");
            let mut principal = ctx.principal.clone();
            principal.claims.push(Claim::new("refreshed", "yes"));
            ctx.replace_principal(principal);
            if renew {
                ctx.set_should_renew(true);
            }
            ctx
        });
    });
    let cookie = cookie_header(&app.handle(get("/login", &[])).await);

    // Replaced for this request only: no cookie is written.
    let replaced = app.handle(get("/me", &[("cookie", &cookie)])).await;
    assert!(set_cookies(&replaced).is_empty());
    assert_eq!(body_text(replaced).await, "u1|sub,role,refreshed|3");

    // With should_renew the new principal is persisted.
    let renewed = app
        .handle(get("/me", &[("cookie", &cookie), ("x-renew", "1")]))
        .await;
    let new_cookie = cookie_header(&renewed);
    assert!(!new_cookie.is_empty());
    assert_eq!(body_text(renewed).await, "u1|sub,role,refreshed|3");

    // The renewed cookie carries the extra claim (the event adds another on top).
    let later = app.handle(get("/me", &[("cookie", &new_cookie)])).await;
    assert_eq!(body_text(later).await, "u1|sub,role,refreshed,refreshed|4");
}

#[tokio::test]
async fn validate_principal_sees_sliding_renewal_and_can_cancel_it() {
    let clock = TestClock::new();
    let app = app(&clock, |o| {
        o.events.on_validate_principal(|mut ctx| async move {
            if ctx.should_renew() && ctx.request.headers().contains_key("x-no-renew") {
                ctx.set_should_renew(false);
            }
            ctx
        });
    });
    let cookie = cookie_header(&app.handle(get("/login", &[])).await);
    clock.advance(8 * DAY);

    let cancelled = app
        .handle(get("/me", &[("cookie", &cookie), ("x-no-renew", "1")]))
        .await;
    assert_eq!(cancelled.status(), StatusCode::OK);
    assert!(set_cookies(&cancelled).is_empty());

    let renewed = app.handle(get("/me", &[("cookie", &cookie)])).await;
    assert_eq!(set_cookies(&renewed).len(), 1);
}

#[tokio::test]
async fn signing_in_event_can_change_principal_properties_and_cookie() {
    let clock = TestClock::new();
    let app = app(&clock, |o| {
        o.events.on_signing_in(|mut ctx| async move {
            ctx.principal.claims.push(Claim::new("amr", "pwd"));
            ctx.properties.is_persistent = true;
            ctx.cookie_options.path = "/app".to_string();
            ctx
        });
    });

    let login = app.handle(get("/login", &[])).await;
    let set_cookie = set_cookies(&login).remove(0);
    assert!(set_cookie.contains("Path=/app"), "{set_cookie}");
    assert!(
        set_cookie.contains(&format!("Max-Age={}", 14 * DAY)),
        "{set_cookie}"
    );

    let cookie = cookie_header(&login);
    let me = app.handle(get("/me", &[("cookie", &cookie)])).await;
    assert_eq!(body_text(me).await, "u1|sub,role,amr|3");
}

#[test]
fn invalid_part_b_options_fail_the_build() {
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
            o.with_logout_path("//evil.example/logout");
        })
        .contains("logout_path")
    );
    assert!(
        build_error(|o| {
            o.with_chunk_size(Some(40));
        })
        .contains("chunk_size")
    );
    assert!(
        build_error(|o| {
            o.with_chunk_size(Some(8000));
        })
        .contains("chunk_size")
    );
}

use bytes::Bytes;
use http::header::{CACHE_CONTROL, COOKIE, PRAGMA, SET_COOKIE};
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full};
use rustnx_web::{
    Antiforgery, AntiforgeryFilter, AntiforgeryOptions, AntiforgeryServiceCollectionExt,
    AntiforgeryTokenOptions, FromServices, RequestContext, Results, WebApplication,
};
use serde_json::Value;

fn req(method: &str, uri: &str, headers: &[(&str, &str)]) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method(method).uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(Full::new(Bytes::new())).unwrap()
}

async fn body_json(res: http::Response<rustnx_web::WebBody>) -> Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn extract_cookie_pair(set_cookie_header: &str) -> String {
    set_cookie_header
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_string()
}

fn test_secret(byte: u8) -> Vec<u8> {
    vec![byte; 32]
}

#[test]
fn rejects_short_signing_key() {
    let err = Antiforgery::new(AntiforgeryOptions::new(vec![1; 31])).unwrap_err();
    assert!(err.to_string().contains("at least 32 bytes"));
}

#[tokio::test]
async fn issues_reuses_and_validates_tokens_via_middleware() {
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(test_secret(1));
    });

    let mut app = builder.build();
    app.use_antiforgery();

    app.map_get(
        "/antiforgery",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            let tokens = af.get_and_store_tokens(&ctx).unwrap();
            Results::json(StatusCode::OK, &tokens)
        },
    )
    .unwrap();

    app.map_post("/items", || async {
        Results::text(StatusCode::OK, "created")
    })
    .unwrap();

    // Safe GET passes without tokens and issues cookie + request_token.
    let issue_res = app.handle(req("GET", "/antiforgery", &[])).await;
    assert_eq!(issue_res.status(), StatusCode::OK);
    assert_eq!(issue_res.headers()[CACHE_CONTROL], "no-store");
    assert_eq!(issue_res.headers()[PRAGMA], "no-cache");

    let set_cookie = issue_res.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.starts_with("RustNX.Antiforgery="));
    assert!(set_cookie.contains("Path=/"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(!set_cookie.contains("Secure"));

    let cookie_pair = extract_cookie_pair(&set_cookie);
    let body = body_json(issue_res).await;
    let request_token = body["request_token"].as_str().unwrap().to_string();
    assert_eq!(body["header_name"], "X-CSRF-Token");
    assert_eq!(request_token.len(), 64);

    // Second GET with valid cookie reuses the same cookie and returns the same request_token.
    let reissue_res = app
        .handle(req(
            "GET",
            "/antiforgery",
            &[(COOKIE.as_str(), &cookie_pair)],
        ))
        .await;
    let reissue_body = body_json(reissue_res).await;
    assert_eq!(reissue_body["request_token"], request_token);

    // POST without tokens -> 403 Problem Details with code: "antiforgery.invalid".
    let missing = app.handle(req("POST", "/items", &[])).await;
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);
    let missing_body = body_json(missing).await;
    assert_eq!(missing_body["code"], "antiforgery.invalid");

    // POST with wrong header -> 403.
    let wrong = app
        .handle(req(
            "POST",
            "/items",
            &[
                (COOKIE.as_str(), &cookie_pair),
                ("X-CSRF-Token", &"0".repeat(64)),
            ],
        ))
        .await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);

    // POST with duplicate cookies -> 403.
    let dup_cookie = format!("{cookie_pair}; {cookie_pair}");
    let dup = app
        .handle(req(
            "POST",
            "/items",
            &[
                (COOKIE.as_str(), &dup_cookie),
                ("X-CSRF-Token", &request_token),
            ],
        ))
        .await;
    assert_eq!(dup.status(), StatusCode::FORBIDDEN);

    // POST with valid cookie + header -> 200 OK.
    let ok = app
        .handle(req(
            "POST",
            "/items",
            &[
                (COOKIE.as_str(), &cookie_pair),
                ("X-CSRF-Token", &request_token),
            ],
        ))
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn https_uses_host_prefix_and_secure_attribute() {
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(test_secret(2));
    });

    let mut app = builder.build();
    app.use_middleware(|ctx, next| async move {
        ctx.set_scheme("https");
        next.run(ctx).await
    });
    app.map_get(
        "/antiforgery",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            Results::json(StatusCode::OK, &af.get_and_store_tokens(&ctx).unwrap())
        },
    )
    .unwrap();

    let res = app.handle(req("GET", "/antiforgery", &[])).await;
    let set_cookie = res.headers()[SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.starts_with("__Host-RustNX.Antiforgery="));
    assert!(set_cookie.contains("; Secure"));
}

#[tokio::test]
async fn session_binding_and_rotation_invalidate_stale_tokens() {
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(test_secret(3))
            .with_session_cookie("session");
    });

    let mut app = builder.build();
    app.use_antiforgery();

    app.map_get(
        "/antiforgery",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            Results::json(StatusCode::OK, &af.get_and_store_tokens(&ctx).unwrap())
        },
    )
    .unwrap();

    app.map_post(
        "/login",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            let tokens = af
                .get_and_store_tokens_with(&ctx, {
                    let mut options = AntiforgeryTokenOptions::default();
                    options.rotate = true;
                    options.session_token = Some(Some("sess-user-1".to_string()));
                    options
                })
                .unwrap();
            Results::json(StatusCode::OK, &tokens)
        },
    )
    .unwrap();

    app.map_post("/transfer", || async {
        Results::text(StatusCode::OK, "done")
    })
    .unwrap();

    // Anonymous token.
    let anon_res = app.handle(req("GET", "/antiforgery", &[])).await;
    let anon_cookie = extract_cookie_pair(anon_res.headers()[SET_COOKIE].to_str().unwrap());
    let anon_token = body_json(anon_res).await["request_token"]
        .as_str()
        .unwrap()
        .to_string();

    // Login with anonymous token succeeds and rotates cookie bound to sess-user-1.
    let login_res = app
        .handle(req(
            "POST",
            "/login",
            &[
                (COOKIE.as_str(), &anon_cookie),
                ("X-CSRF-Token", &anon_token),
            ],
        ))
        .await;
    assert_eq!(login_res.status(), StatusCode::OK);
    let auth_cookie = extract_cookie_pair(login_res.headers()[SET_COOKIE].to_str().unwrap());
    let auth_token = body_json(login_res).await["request_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(auth_cookie, anon_cookie);
    assert_ne!(auth_token, anon_token);

    // Anonymous token cannot be used once session=sess-user-1 is present.
    let stale = app
        .handle(req(
            "POST",
            "/transfer",
            &[
                (
                    COOKIE.as_str(),
                    &format!("{anon_cookie}; session=sess-user-1"),
                ),
                ("X-CSRF-Token", &anon_token),
            ],
        ))
        .await;
    assert_eq!(stale.status(), StatusCode::FORBIDDEN);

    // Rotated token bound to sess-user-1 succeeds.
    let valid = app
        .handle(req(
            "POST",
            "/transfer",
            &[
                (
                    COOKIE.as_str(),
                    &format!("{auth_cookie}; session=sess-user-1"),
                ),
                ("X-CSRF-Token", &auth_token),
            ],
        ))
        .await;
    assert_eq!(valid.status(), StatusCode::OK);

    // Same token under a different session fails.
    let wrong_session = app
        .handle(req(
            "POST",
            "/transfer",
            &[
                (
                    COOKIE.as_str(),
                    &format!("{auth_cookie}; session=sess-user-2"),
                ),
                ("X-CSRF-Token", &auth_token),
            ],
        ))
        .await;
    assert_eq!(wrong_session.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn supports_ignore_and_require_metadata_and_endpoint_filter() {
    // Mode 1: global middleware with ignore_antiforgery()
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(test_secret(4));
    });
    let mut app = builder.build();
    app.use_antiforgery();
    app.map_post("/webhook", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap()
        .ignore_antiforgery();
    app.map_post("/protected", || async {
        Results::text(StatusCode::OK, "ok")
    })
    .unwrap();

    assert_eq!(
        app.handle(req("POST", "/webhook", &[])).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app.handle(req("POST", "/protected", &[])).await.status(),
        StatusCode::FORBIDDEN
    );

    // Mode 2: opt-in AntiforgeryFilter on a group without global middleware
    let mut builder2 = WebApplication::builder();
    builder2
        .services()
        .add_antiforgery(|options| {
            options.with_secret(test_secret(5));
        })
        .unwrap();
    let mut app2 = builder2.build();

    app2.map_post("/public", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();
    {
        let mut group = app2.group("/identity");
        group.add_endpoint_filter_service::<AntiforgeryFilter>();
        group
            .map_post("/logout", || async { Results::text(StatusCode::OK, "ok") })
            .unwrap();
    }

    assert_eq!(
        app2.handle(req("POST", "/public", &[])).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app2.handle(req("POST", "/identity/logout", &[]))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn accepts_urlencoded_form_field_token_and_rejects_duplicates() {
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(test_secret(6));
    });

    let mut app = builder.build();
    app.use_antiforgery();
    app.map_get(
        "/antiforgery",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            Results::json(StatusCode::OK, &af.get_and_store_tokens(&ctx).unwrap())
        },
    )
    .unwrap();
    app.map_post("/form", || async { Results::text(StatusCode::OK, "saved") })
        .unwrap();

    let issue_res = app.handle(req("GET", "/antiforgery", &[])).await;
    let cookie_pair = extract_cookie_pair(issue_res.headers()[SET_COOKIE].to_str().unwrap());
    let body = body_json(issue_res).await;
    let request_token = body["request_token"].as_str().unwrap().to_string();
    assert_eq!(body["form_field_name"], "__RequestVerificationToken");

    let form_req = |form_body: String| {
        Request::builder()
            .method("POST")
            .uri("/form")
            .header(COOKIE.as_str(), &cookie_pair)
            .header(
                "content-type",
                "application/x-www-form-urlencoded; charset=utf-8",
            )
            .body(Full::new(Bytes::from(form_body)))
            .unwrap()
    };

    // Valid form field token without X-CSRF-Token header -> 200 OK.
    let ok = app
        .handle(form_req(format!(
            "name=alice&__RequestVerificationToken={request_token}"
        )))
        .await;
    assert_eq!(ok.status(), StatusCode::OK);

    // Duplicate form field -> 403 Forbidden.
    let dup = app
        .handle(form_req(format!(
            "__RequestVerificationToken={request_token}&__RequestVerificationToken={request_token}"
        )))
        .await;
    assert_eq!(dup.status(), StatusCode::FORBIDDEN);

    // Wrong form field token -> 403 Forbidden.
    let wrong = app
        .handle(form_req(format!(
            "__RequestVerificationToken={}",
            "0".repeat(64)
        )))
        .await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
}

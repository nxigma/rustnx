use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
    Claim, ClaimsPrincipal, FromUser, constant_time_eq, issue_hs256_token,
};
use rustnx_web::{Results, WebApplication};
use serde_json::{Map, Value};

const TEST_SECRET: &[u8] = b"super-secret-signing-key-for-tests-1234";

fn req(method: Method, path: &str, headers: &[(&str, &str)]) -> Request<Empty<bytes::Bytes>> {
    let mut builder = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    builder.body(Empty::new()).unwrap()
}

async fn body_text(res: rustnx_web::WebResponse) -> String {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn make_token(sub: &str, roles: &[&str], extra: &[(&str, &str)]) -> String {
    let mut claims = Map::new();
    claims.insert("sub".to_string(), Value::from(sub));
    claims.insert(
        "roles".to_string(),
        Value::Array(roles.iter().map(|r| Value::from(*r)).collect()),
    );
    for (k, v) in extra {
        claims.insert((*k).to_string(), Value::from(*v));
    }
    issue_hs256_token(TEST_SECRET, claims, 3600).unwrap()
}

#[tokio::test]
async fn jwt_bearer_authenticates_and_enforces_roles_and_policies() {
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(|o| {
        o.with_hs256_secret(TEST_SECRET);
    });
    builder
        .services()
        .add_authorization()
        .add_policy("CanExport", |p| {
            p.require_claim("scope", Some("export".to_string()))
        });

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    app.map_get("/public", |FromUser(user): FromUser| async move {
        Results::text(
            StatusCode::OK,
            if user.is_authenticated {
                "auth"
            } else {
                "anon"
            },
        )
    })
    .unwrap();

    app.map_get("/me", |FromUser(user): FromUser| async move {
        Results::text(
            StatusCode::OK,
            user.subject().unwrap_or("unknown").to_string(),
        )
    })
    .unwrap()
    .require_authorization();

    app.map_get("/admin", || async {
        Results::text(StatusCode::OK, "admin-ok")
    })
    .unwrap()
    .require_role("admin");

    app.map_get("/export", || async {
        Results::text(StatusCode::OK, "exported")
    })
    .unwrap()
    .require_authorization_policy("CanExport");

    // Public works anonymously
    let pub_res = app.handle(req(Method::GET, "/public", &[])).await;
    assert_eq!(pub_res.status(), StatusCode::OK);
    assert_eq!(body_text(pub_res).await, "anon");

    // Protected rejects unauthenticated with 401 + WWW-Authenticate
    let unauth = app.handle(req(Method::GET, "/me", &[])).await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauth.headers().get(header::WWW_AUTHENTICATE).unwrap(),
        "Bearer"
    );

    // Invalid JWT yields 401
    let bad_jwt = app
        .handle(req(
            Method::GET,
            "/me",
            &[("authorization", "Bearer invalid.jwt.token")],
        ))
        .await;
    assert_eq!(bad_jwt.status(), StatusCode::UNAUTHORIZED);

    // Valid user token passes /me, gets 403 on /admin and /export
    let user_token = format!("Bearer {}", make_token("user-1", &["member"], &[]));
    let me_res = app
        .handle(req(Method::GET, "/me", &[("authorization", &user_token)]))
        .await;
    assert_eq!(me_res.status(), StatusCode::OK);
    assert_eq!(body_text(me_res).await, "user-1");

    let forbidden_admin = app
        .handle(req(
            Method::GET,
            "/admin",
            &[("authorization", &user_token)],
        ))
        .await;
    assert_eq!(forbidden_admin.status(), StatusCode::FORBIDDEN);

    let forbidden_export = app
        .handle(req(
            Method::GET,
            "/export",
            &[("authorization", &user_token)],
        ))
        .await;
    assert_eq!(forbidden_export.status(), StatusCode::FORBIDDEN);

    // Admin + export scope token succeeds everywhere
    let admin_token = format!(
        "Bearer {}",
        make_token("admin-1", &["admin"], &[("scope", "export")])
    );
    let admin_res = app
        .handle(req(
            Method::GET,
            "/admin",
            &[("authorization", &admin_token)],
        ))
        .await;
    assert_eq!(admin_res.status(), StatusCode::OK);

    let export_res = app
        .handle(req(
            Method::GET,
            "/export",
            &[("authorization", &admin_token)],
        ))
        .await;
    assert_eq!(export_res.status(), StatusCode::OK);
}

#[tokio::test]
async fn route_group_authorization_inherits_and_allows_anonymous_override_and_api_key() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_authentication()
        .add_jwt_bearer(|o| {
            o.with_hs256_secret(TEST_SECRET);
        })
        .add_api_key(|o| {
            o.with_validator(|key| async move {
                constant_time_eq(key.as_bytes(), b"secret-key-1").then(|| {
                    ClaimsPrincipal::authenticated(
                        "ApiKey",
                        vec![
                            Claim::new("sub", "svc-worker"),
                            Claim::new("role", "service"),
                        ],
                    )
                })
            });
        });
    // Only the default scheme (Bearer) runs globally; the policy opts into API keys too.
    builder
        .services()
        .add_authorization()
        .set_default_policy(|policy| {
            policy
                .require_authenticated_user()
                .add_authentication_schemes(["Bearer", "ApiKey"])
        });

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    {
        let mut api = app.group("/api");
        api.require_authorization();

        api.map_get("/status", || async { Results::text(StatusCode::OK, "ok") })
            .unwrap()
            .allow_anonymous();

        api.map_get("/data", |FromUser(user): FromUser| async move {
            Results::text(StatusCode::OK, user.subject().unwrap_or("none").to_string())
        })
        .unwrap();
    }

    // /api/status overrides group with allow_anonymous()
    let status = app.handle(req(Method::GET, "/api/status", &[])).await;
    assert_eq!(status.status(), StatusCode::OK);

    // /api/data inherits require_authorization() -> 401 without credentials
    let data_unauth = app.handle(req(Method::GET, "/api/data", &[])).await;
    assert_eq!(data_unauth.status(), StatusCode::UNAUTHORIZED);

    // /api/data accepts X-Api-Key scheme
    let data_key = app
        .handle(req(
            Method::GET,
            "/api/data",
            &[("x-api-key", "secret-key-1")],
        ))
        .await;
    assert_eq!(data_key.status(), StatusCode::OK);
    assert_eq!(body_text(data_key).await, "svc-worker");
}

#[tokio::test]
async fn protected_endpoint_fails_closed_when_use_authorization_is_omitted() {
    let mut app = WebApplication::builder().build();
    app.map_get("/secret", || async {
        Results::text(StatusCode::OK, "leaked")
    })
    .unwrap()
    .require_authorization();

    // Startup validation rejects starting the host without use_authorization().
    let startup_err = app
        .start_host()
        .await
        .expect_err("start_host must reject protected endpoints without use_authorization()");
    assert!(startup_err.to_string().contains("use_authorization"));

    // Direct handle() also fails closed instead of returning 200 OK.
    let response = app.handle(req(Method::GET, "/secret", &[])).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn fallback_policy_protects_unmarked_routes_while_allow_anonymous_remains_open() {
    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(|o| {
        o.with_hs256_secret(TEST_SECRET);
    });
    builder
        .services()
        .add_authorization()
        .set_fallback_policy(|p| p.require_authenticated_user());

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    app.map_get("/unmarked", || async {
        Results::text(StatusCode::OK, "ok")
    })
    .unwrap();
    app.map_get("/health", || async {
        Results::text(StatusCode::OK, "healthy")
    })
    .unwrap()
    .allow_anonymous();

    let unmarked = app.handle(req(Method::GET, "/unmarked", &[])).await;
    assert_eq!(unmarked.status(), StatusCode::UNAUTHORIZED);

    let health = app.handle(req(Method::GET, "/health", &[])).await;
    assert_eq!(health.status(), StatusCode::OK);

    let token = format!("Bearer {}", make_token("user-2", &[], &[]));
    let authed = app
        .handle(req(Method::GET, "/unmarked", &[("authorization", &token)]))
        .await;
    assert_eq!(authed.status(), StatusCode::OK);
}

#[test]
fn invalid_options_fail_the_build_and_constant_time_eq() {
    let build = |configure: fn(rustnx_auth::AuthenticationBuilder<'_>)| {
        let mut builder = WebApplication::builder();
        configure(builder.services().add_authentication());
        builder.try_build().err().map(|error| error.to_string())
    };
    // A short HS256 secret is reported at build, not by a panic while configuring.
    let error = build(|auth| {
        auth.add_jwt_bearer(|o| {
            o.with_hs256_secret(b"too-short");
        });
    });
    assert!(error.unwrap().contains("at least 32 bytes"));
    let error = build(|auth| {
        auth.add_jwt_bearer(|o| {
            o.with_hs256_secret(TEST_SECRET);
        });
    });
    assert!(error.is_none());
    // API keys need a validator and a valid header name.
    let error = build(|auth| {
        auth.add_api_key(|_| {});
    });
    assert!(error.unwrap().contains("with_validator"));
    let error = build(|auth| {
        auth.add_api_key(|o| {
            o.with_validator(|_| async { None })
                .with_header("bad header");
        });
    });
    assert!(error.unwrap().contains("header name"));

    assert!(constant_time_eq(b"secret-key-1", b"secret-key-1"));
    assert!(!constant_time_eq(b"secret-key-1", b"secret-key-2"));
    assert!(!constant_time_eq(b"secret-key-1", b"short"));
}

#[tokio::test]
async fn jwt_validates_nbf_and_accepts_case_insensitive_bearer_scheme() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut builder = WebApplication::builder();
    builder.services().add_authentication().add_jwt_bearer(|o| {
        o.with_hs256_secret(TEST_SECRET);
    });
    builder.services().add_authorization();

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/me", |FromUser(user): FromUser| async move {
        Results::text(StatusCode::OK, user.subject().unwrap_or("anon").to_string())
    })
    .unwrap()
    .require_authorization();

    // Case-insensitive Bearer scheme ("BEARER" and "BeArEr")
    let valid_jwt = make_token("case-user", &[], &[]);
    for prefix in ["BEARER", "BeArEr"] {
        let header_val = format!("{prefix} {valid_jwt}");
        let res = app
            .handle(req(Method::GET, "/me", &[("authorization", &header_val)]))
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(body_text(res).await, "case-user");
    }

    // Future nbf claim is rejected with 401
    let future_nbf = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let mut claims = Map::new();
    claims.insert("sub".to_string(), Value::from("early-user"));
    claims.insert("nbf".to_string(), Value::from(future_nbf));
    let early_jwt = issue_hs256_token(TEST_SECRET, claims, 7200).unwrap();
    let early_header = format!("Bearer {early_jwt}");
    let rejected = app
        .handle(req(Method::GET, "/me", &[("authorization", &early_header)]))
        .await;
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
}

use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    ApiKeyOptions, AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, Claim, ClaimsPrincipal, FromUser, JwtBearerOptions, issue_hs256_token,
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
    builder
        .services()
        .add_authentication()
        .add_jwt_bearer(JwtBearerOptions::with_hs256_secret(TEST_SECRET));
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
        .add_jwt_bearer(JwtBearerOptions::with_hs256_secret(TEST_SECRET))
        .add_api_key(ApiKeyOptions::new(|key| async move {
            (key == "secret-key-1").then(|| {
                ClaimsPrincipal::authenticated(
                    "ApiKey",
                    vec![
                        Claim::new("sub", "svc-worker"),
                        Claim::new("role", "service"),
                    ],
                )
            })
        }));
    builder.services().add_authorization();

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

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{Results, WebApplication};

fn request(method: &str, uri: &str, headers: &[(&str, &str)]) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method(method).uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(Full::new(Bytes::new())).unwrap()
}

#[tokio::test]
async fn cors_preflight_and_actual_requests_apply_policy_headers() {
    let mut builder = WebApplication::builder();
    builder.add_cors(|cors| {
        cors.add_default_policy(|policy| {
            policy
                .with_origins(["https://app.example.com"])
                .with_methods(["GET", "POST"])
                .with_headers(["Authorization", "Content-Type"])
                .with_exposed_headers(["X-Request-Id"])
                .allow_credentials()
                .set_preflight_max_age(600);
        });
    });

    let mut app = builder.build();
    app.use_cors();
    app.map_get("/items", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();

    // Allowed preflight
    let preflight = app
        .handle(request(
            "OPTIONS",
            "/items",
            &[
                ("origin", "https://app.example.com"),
                ("access-control-request-method", "POST"),
            ],
        ))
        .await;
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        preflight.headers()["access-control-allow-origin"],
        "https://app.example.com"
    );
    assert_eq!(
        preflight.headers()["access-control-allow-credentials"],
        "true"
    );
    assert_eq!(
        preflight.headers()["access-control-allow-methods"],
        "GET, POST"
    );
    assert_eq!(
        preflight.headers()["access-control-allow-headers"],
        "Authorization, Content-Type"
    );
    assert_eq!(preflight.headers()["access-control-max-age"], "600");
    assert_eq!(preflight.headers()["vary"], "Origin");

    // Disallowed origin preflight omits ACAO
    let blocked_preflight = app
        .handle(request(
            "OPTIONS",
            "/items",
            &[
                ("origin", "https://evil.example.com"),
                ("access-control-request-method", "POST"),
            ],
        ))
        .await;
    assert_eq!(blocked_preflight.status(), StatusCode::NO_CONTENT);
    assert!(
        !blocked_preflight
            .headers()
            .contains_key("access-control-allow-origin")
    );

    // Actual request reflects origin and exposed headers
    let actual = app
        .handle(request(
            "GET",
            "/items",
            &[("origin", "https://app.example.com")],
        ))
        .await;
    assert_eq!(actual.status(), StatusCode::OK);
    assert_eq!(
        actual.headers()["access-control-allow-origin"],
        "https://app.example.com"
    );
    assert_eq!(
        actual.headers()["access-control-expose-headers"],
        "X-Request-Id"
    );
}

#[tokio::test]
async fn cors_endpoint_and_group_overrides_select_policy_or_disable_cors() {
    let mut builder = WebApplication::builder();
    builder.add_cors(|cors| {
        cors.add_default_policy(|p| {
            p.allow_any_origin().allow_any_method().allow_any_header();
        })
        .add_policy("PartnerOnly", |p| {
            p.is_origin_allowed(|origin| origin.ends_with(".partner.dev"))
                .with_methods(["GET"]);
        });
    });

    let mut app = builder.build();
    app.use_cors();

    app.map_get("/public", || async { Results::ok() }).unwrap();

    app.map_get("/internal", || async { Results::ok() })
        .unwrap()
        .disable_cors();

    {
        let mut partner = app.group("/partner");
        partner.require_cors_policy("PartnerOnly");
        partner
            .map_get("/data", || async { Results::ok() })
            .unwrap();
    }

    // Default wildcard policy on /public
    let public = app
        .handle(request("GET", "/public", &[("origin", "https://any.test")]))
        .await;
    assert_eq!(public.headers()["access-control-allow-origin"], "*");

    // Disabled on /internal
    let internal = app
        .handle(request(
            "GET",
            "/internal",
            &[("origin", "https://any.test")],
        ))
        .await;
    assert!(
        !internal
            .headers()
            .contains_key("access-control-allow-origin")
    );

    // Named policy inherited from group on /partner/data
    let allowed_partner = app
        .handle(request(
            "GET",
            "/partner/data",
            &[("origin", "https://portal.partner.dev")],
        ))
        .await;
    assert_eq!(
        allowed_partner.headers()["access-control-allow-origin"],
        "https://portal.partner.dev"
    );

    let rejected_partner = app
        .handle(request(
            "GET",
            "/partner/data",
            &[("origin", "https://other.dev")],
        ))
        .await;
    assert!(
        !rejected_partner
            .headers()
            .contains_key("access-control-allow-origin")
    );
}

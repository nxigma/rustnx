use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{CancellationToken, RequestContext, Results, WebApplication, WebResponse};
use serde_json::{Value, json};

fn request(uri: &str, headers: &[(&str, &str)]) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method("GET").uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(Full::new(Bytes::new())).unwrap()
}

fn body_json(response: &WebResponse) -> Value {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn forwarded_headers_applies_from_trusted_proxy_and_ignores_untrusted_peer() {
    let mut builder = WebApplication::builder();
    builder.configure_forwarded_headers(|opts| {
        opts.known_networks.push("10.0.0.0/8".to_string());
        opts.forward_limit = Some(2);
        opts.allowed_hosts.push("api.example.com".to_string());
    });

    let mut app = builder.build();
    app.use_forwarded_headers();
    app.map_get("/who", |ctx: RequestContext| async move {
        Results::json(
            StatusCode::OK,
            &json!({
                "ip": ctx.client_ip(),
                "scheme": ctx.scheme(),
                "isHttps": ctx.is_https(),
                "host": ctx.host(),
            }),
        )
    })
    .unwrap();

    let token = CancellationToken::new();

    // 1. Trusted loopback proxy with 2 hops (10.1.2.3 is in known_networks, peeled to 203.0.113.9)
    let trusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50000);
    let ok = app
        .handle_with_peer_and_shutdown(
            request(
                "/who",
                &[
                    ("host", "internal.local"),
                    ("x-forwarded-for", "198.51.100.1, 203.0.113.9, 10.1.2.3"),
                    ("x-forwarded-proto", "https"),
                    ("x-forwarded-host", "api.example.com"),
                ],
            ),
            Some(trusted_peer),
            &token,
        )
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        body_json(&ok),
        json!({
            "ip": "203.0.113.9",
            "scheme": "https",
            "isHttps": true,
            "host": "api.example.com",
        })
    );

    // 2. Untrusted peer cannot spoof forwarded headers
    let untrusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 55)), 50001);
    let spoofing = app
        .handle_with_peer_and_shutdown(
            request(
                "/who",
                &[
                    ("host", "public.local"),
                    ("x-forwarded-for", "1.2.3.4"),
                    ("x-forwarded-proto", "https"),
                    ("x-forwarded-host", "api.example.com"),
                ],
            ),
            Some(untrusted_peer),
            &token,
        )
        .await;
    assert_eq!(
        body_json(&spoofing),
        json!({
            "ip": "192.0.2.55",
            "scheme": "http",
            "isHttps": false,
            "host": "public.local",
        })
    );

    // 3. Disallowed forwarded host is ignored, while allowed proto/ip still apply
    let bad_host = app
        .handle_with_peer_and_shutdown(
            request(
                "/who",
                &[
                    ("host", "internal.local"),
                    ("x-forwarded-host", "evil.attacker.com"),
                    ("x-forwarded-proto", "https"),
                ],
            ),
            Some(trusted_peer),
            &token,
        )
        .await;
    assert_eq!(body_json(&bad_host)["host"], "internal.local");
    assert_eq!(body_json(&bad_host)["isHttps"], true);
}

#[tokio::test]
async fn rfc7239_forwarded_header_is_supported_when_trust_all_enabled() {
    let mut builder = WebApplication::builder();
    builder.configure_forwarded_headers(|opts| {
        opts.trust_all = true;
        opts.allowed_hosts.push("edge.nxigma.dev".to_string());
    });

    let mut app = builder.build();
    app.use_forwarded_headers();
    app.map_get("/who", |ctx: RequestContext| async move {
        Results::json(
            StatusCode::OK,
            &json!({
                "ip": ctx.client_ip(),
                "scheme": ctx.scheme(),
                "host": ctx.host(),
            }),
        )
    })
    .unwrap();

    let response = app
        .handle(request(
            "/who",
            &[(
                "forwarded",
                "for=192.0.2.60;proto=https;host=edge.nxigma.dev",
            )],
        ))
        .await;

    assert_eq!(
        body_json(&response),
        json!({
            "ip": "192.0.2.60",
            "scheme": "https",
            "host": "edge.nxigma.dev",
        })
    );
}

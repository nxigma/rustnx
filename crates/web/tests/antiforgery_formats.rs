//! Antiforgery: multipart request tokens, one cookie per request, and Data Protection tokens.

use bytes::Bytes;
use http::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full};
use rustnx_web::{
    Antiforgery, AntiforgeryOptions, AntiforgeryServiceCollectionExt, AntiforgeryTokenOptions,
    DataProtectionServiceCollectionExt, FromServices, RequestContext, Results, WebApplication,
    WebResponse,
};
use serde_json::Value;

fn req(method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method(method).uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

async fn body_json(res: WebResponse) -> Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn set_cookies(response: &WebResponse) -> Vec<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect()
}

fn pair(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().to_string()
}

fn hmac_app() -> WebApplication {
    let mut builder = WebApplication::builder();
    builder.add_antiforgery(|af| {
        af.with_secret(vec![7; 32]);
    });
    finish(builder.build())
}

fn dp_app(keys: std::sync::Arc<dyn rustnx_web::KeyStore>) -> WebApplication {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_data_protection(move |o| {
            o.with_shared_key_store(keys);
        })
        .unwrap();
    builder
        .services()
        .add_antiforgery(|af| {
            af.with_data_protection();
        })
        .unwrap();
    finish(builder.build())
}

fn finish(mut app: WebApplication) -> WebApplication {
    app.use_antiforgery();
    app.map_get(
        "/antiforgery",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            Results::json(StatusCode::OK, &af.get_and_store_tokens(&ctx).unwrap())
        },
    )
    .unwrap();
    // Rotates, then reads the tokens again in the same request, like sign-in followed by an
    // endpoint returning the tokens.
    app.map_get(
        "/rotate-then-read",
        |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
            let mut rotate = AntiforgeryTokenOptions::default();
            rotate.rotate = true;
            let rotated = af.get_and_store_tokens_with(&ctx, rotate).unwrap();
            let read = af.get_and_store_tokens(&ctx).unwrap();
            assert_eq!(rotated, read);
            assert_eq!(af.issued_tokens(&ctx), Some(read.clone()));
            Results::json(StatusCode::OK, &read)
        },
    )
    .unwrap();
    app.map_post("/items", || async {
        Results::text(StatusCode::OK, "created")
    })
    .unwrap();
    app
}

async fn issue(app: &WebApplication, path: &str, cookie: Option<&str>) -> (String, String) {
    let headers: Vec<(&str, &str)> = cookie.map(|c| (COOKIE.as_str(), c)).into_iter().collect();
    let response = app.handle(req("GET", path, &headers, "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookies = set_cookies(&response);
    assert_eq!(
        cookies.len(),
        1,
        "exactly one antiforgery cookie: {cookies:?}"
    );
    let cookie = pair(&cookies[0]);
    let token = body_json(response).await["request_token"]
        .as_str()
        .unwrap()
        .to_string();
    (cookie, token)
}

fn multipart(boundary: &str, parts: &[(&str, &str)]) -> String {
    let mut body = String::new();
    for (disposition, value) in parts {
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; {disposition}\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    body
}

async fn post_multipart(
    app: &WebApplication,
    cookie: &str,
    content_type: &str,
    body: &str,
) -> StatusCode {
    app.handle(req(
        "POST",
        "/items",
        &[
            (COOKIE.as_str(), cookie),
            (CONTENT_TYPE.as_str(), content_type),
        ],
        body,
    ))
    .await
    .status()
}

#[tokio::test]
async fn multipart_form_requests_carry_the_request_token() {
    let app = hmac_app();
    let (cookie, token) = issue(&app, "/antiforgery", None).await;
    let field = "name=\"__RequestVerificationToken\"";

    let body = multipart(
        "XyZ",
        &[
            ("name=\"title\"", "hello"),
            (field, &token),
            ("name=\"x\"", "1"),
        ],
    );
    let ct = "multipart/form-data; boundary=XyZ";
    assert_eq!(
        post_multipart(&app, &cookie, ct, &body).await,
        StatusCode::OK
    );

    // Quoted boundary.
    let quoted = "multipart/form-data; boundary=\"a b\"";
    let body = multipart("a b", &[(field, &token)]);
    assert_eq!(
        post_multipart(&app, &cookie, quoted, &body).await,
        StatusCode::OK
    );

    // A file part with the field's name is not a token.
    let file = "name=\"__RequestVerificationToken\"; filename=\"t.txt\"";
    let body = multipart("XyZ", &[(file, &token)]);
    assert_eq!(
        post_multipart(&app, &cookie, ct, &body).await,
        StatusCode::FORBIDDEN
    );

    // Duplicate token fields, a wrong token, a missing token, a truncated body.
    let duplicate = multipart("XyZ", &[(field, &token), (field, &token)]);
    assert_eq!(
        post_multipart(&app, &cookie, ct, &duplicate).await,
        StatusCode::FORBIDDEN
    );
    let wrong = multipart("XyZ", &[(field, &"0".repeat(64))]);
    assert_eq!(
        post_multipart(&app, &cookie, ct, &wrong).await,
        StatusCode::FORBIDDEN
    );
    let missing = multipart("XyZ", &[("name=\"title\"", "hello")]);
    assert_eq!(
        post_multipart(&app, &cookie, ct, &missing).await,
        StatusCode::FORBIDDEN
    );
    let truncated = format!("--XyZ\r\nContent-Disposition: form-data; {field}\r\n\r\n{token}");
    assert_eq!(
        post_multipart(&app, &cookie, ct, &truncated).await,
        StatusCode::FORBIDDEN
    );
    let no_boundary = multipart("XyZ", &[(field, &token)]);
    assert_eq!(
        post_multipart(&app, &cookie, "multipart/form-data", &no_boundary).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn rotating_and_reading_in_one_request_writes_one_matching_cookie() {
    let app = hmac_app();
    let (old_cookie, _) = issue(&app, "/antiforgery", None).await;
    let (cookie, token) = issue(&app, "/rotate-then-read", Some(&old_cookie)).await;
    assert_ne!(cookie, old_cookie);

    let status = app
        .handle(req(
            "POST",
            "/items",
            &[(COOKIE.as_str(), &cookie), ("X-CSRF-Token", &token)],
            "",
        ))
        .await
        .status();
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn data_protection_tokens_validate_and_differ_per_issue() {
    let keys: std::sync::Arc<dyn rustnx_web::KeyStore> =
        std::sync::Arc::new(rustnx_web::InMemoryKeyStore::new());
    let app = dp_app(keys.clone());

    let (cookie, token) = issue(&app, "/antiforgery", None).await;
    // A protected payload, not the 64-character hex token of the HMAC format.
    let value = cookie.split_once('=').unwrap().1;
    assert!(
        value.len() > 64 && !value.bytes().all(|b| b.is_ascii_hexdigit()),
        "{value}"
    );
    // Reusing the cookie yields a different (re-encrypted) request token that is also valid.
    let (same_cookie, second_token) = issue(&app, "/antiforgery", Some(&cookie)).await;
    assert_eq!(same_cookie, cookie);
    assert_ne!(second_token, token);

    let post = |cookie: String, token: String| {
        let app = &app;
        async move {
            app.handle(req(
                "POST",
                "/items",
                &[(COOKIE.as_str(), &cookie), ("X-CSRF-Token", &token)],
                "",
            ))
            .await
            .status()
        }
    };
    assert_eq!(post(cookie.clone(), token.clone()).await, StatusCode::OK);
    assert_eq!(post(cookie.clone(), second_token).await, StatusCode::OK);

    // A token for another cookie, a hex HMAC-style token, and a tampered token fail.
    let (other_cookie, other_token) = issue(&app, "/antiforgery", None).await;
    assert_eq!(
        post(cookie.clone(), other_token).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(cookie.clone(), "a".repeat(64)).await,
        StatusCode::FORBIDDEN
    );
    let mut tampered = token.clone().into_bytes();
    let mid = tampered.len() / 2;
    tampered[mid] = if tampered[mid] == b'A' { b'B' } else { b'A' };
    assert_eq!(
        post(cookie.clone(), String::from_utf8(tampered).unwrap()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(other_cookie, token.clone()).await,
        StatusCode::FORBIDDEN
    );

    // Another key ring cannot read the cookie; the same key ring (another instance) can.
    let other_ring = dp_app(std::sync::Arc::new(rustnx_web::InMemoryKeyStore::new()));
    let status = other_ring
        .handle(req(
            "POST",
            "/items",
            &[(COOKIE.as_str(), &cookie), ("X-CSRF-Token", &token)],
            "",
        ))
        .await
        .status();
    assert_eq!(status, StatusCode::FORBIDDEN);
    let same_ring = dp_app(keys);
    let status = same_ring
        .handle(req(
            "POST",
            "/items",
            &[(COOKIE.as_str(), &cookie), ("X-CSRF-Token", &token)],
            "",
        ))
        .await
        .status();
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn data_protection_format_needs_a_provider_but_no_key() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_antiforgery(|af| {
            af.with_data_protection();
        })
        .unwrap();
    let error = builder
        .try_build()
        .err()
        .expect("build must fail")
        .to_string();
    assert!(error.contains("add_data_protection"), "{error}");

    let mut options = AntiforgeryOptions::default();
    options.with_data_protection();
    assert!(options.validate().is_ok());
    assert!(Antiforgery::new(options).is_err());
}

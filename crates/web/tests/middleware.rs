use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{Results, WebApplication, WebError};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[tokio::test]
async fn middleware_runs_in_registration_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut app = WebApplication::builder().build();

    for name in ["first", "second"] {
        let log = log.clone();

        app.use_middleware(move |context, next| {
            let log = log.clone();

            async move {
                log.lock().unwrap().push(format!("{name} before"));
                let response = next.run(context).await?;
                log.lock().unwrap().push(format!("{name} after"));
                Ok(response)
            }
        });
    }

    app.map_get("/", || async { Ok(Results::text(StatusCode::OK, "ok")) })
        .unwrap();

    let response = app.handle(request("GET", "/")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "first before",
            "second before",
            "second after",
            "first after"
        ]
    );
}

#[tokio::test]
async fn middleware_can_short_circuit() {
    let called = Arc::new(AtomicBool::new(false));
    let mut app = WebApplication::builder().build();

    app.use_middleware(|_context, _next| async {
        Ok(Results::text(StatusCode::UNAUTHORIZED, "nope"))
    });

    let handler_called = called.clone();
    app.map_get("/", move || {
        let handler_called = handler_called.clone();

        async move {
            handler_called.store(true, Ordering::SeqCst);
            Ok(Results::text(StatusCode::OK, "ok"))
        }
    })
    .unwrap();

    let response = app.handle(request("GET", "/")).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn middleware_can_modify_the_response() {
    let mut app = WebApplication::builder().build();

    app.use_middleware(|context, next| async move {
        let mut response = next.run(context).await?;
        response
            .headers_mut()
            .insert("x-middleware", http::HeaderValue::from_static("yes"));
        Ok(response)
    });

    app.map_get("/", || async { Ok(Results::text(StatusCode::OK, "ok")) })
        .unwrap();

    let response = app.handle(request("GET", "/")).await;

    assert_eq!(response.headers()["x-middleware"], "yes");
}

#[tokio::test]
async fn middleware_can_handle_handler_errors() {
    let mut app = WebApplication::builder().build();

    app.use_middleware(|context, next| async move {
        match next.run(context).await {
            Ok(response) => Ok(response),
            Err(_) => Ok(Results::text(StatusCode::BAD_GATEWAY, "handled")),
        }
    });

    app.map_get("/fail", || async {
        Err::<_, WebError>(WebError::Internal("boom".to_string()))
    })
    .unwrap();

    let response = app.handle(request("GET", "/fail")).await;

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn global_middleware_runs_for_not_found() {
    let seen = Arc::new(AtomicBool::new(false));
    let mut app = WebApplication::builder().build();
    let middleware_seen = seen.clone();

    app.use_middleware(move |context, next| {
        let middleware_seen = middleware_seen.clone();

        async move {
            middleware_seen.store(true, Ordering::SeqCst);
            next.run(context).await
        }
    });

    let response = app.handle(request("GET", "/missing")).await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(seen.load(Ordering::SeqCst));
}

#[tokio::test]
async fn http_logging_middleware_preserves_responses_and_skips_configured_paths() {
    let mut app = WebApplication::builder().build();
    app.use_http_logging_with({
        let mut options = rustnx_web::HttpLoggingOptions::default();
        options.include_query = true;
        options.skip_paths = vec!["/health".to_string()];
        options
    });

    app.map_get("/ok", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();
    app.map_get("/health", || async {
        Results::text(StatusCode::OK, "healthy")
    })
    .unwrap();

    assert_eq!(
        app.handle(request("GET", "/ok?a=1")).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app.handle(request("GET", "/health")).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app.handle(request("GET", "/missing")).await.status(),
        StatusCode::NOT_FOUND
    );
}

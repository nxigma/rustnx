use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{RequestContext, Results, WebApplication};

fn request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

fn body_text(response: &rustnx_web::WebResponse) -> String {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn group_prefixes_registered_routes() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        api.map_get("/hello/:name", |context: RequestContext| async move {
            let name = context.param("name").unwrap_or("world");
            Ok(Results::text(StatusCode::OK, format!("hello {name}")))
        })
        .unwrap();
    }

    let response = app.handle(request("GET", "/api/hello/ada")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "hello ada");

    let response = app.handle(request("GET", "/hello/ada")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn nested_groups_combine_prefixes() {
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        let mut v1 = api.group("/v1");
        v1.map_get("/status", || async {
            Ok(Results::text(StatusCode::OK, "ok"))
        })
        .unwrap();
    }

    let response = app.handle(request("GET", "/api/v1/status")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(&response), "ok");
}

#[tokio::test]
async fn group_middleware_only_applies_to_group_routes() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut app = WebApplication::builder().build();

    {
        let mut api = app.group("/api");
        let group_calls = calls.clone();

        api.use_middleware(move |context, next| {
            let group_calls = group_calls.clone();

            async move {
                group_calls.fetch_add(1, Ordering::SeqCst);
                next.run(context).await
            }
        });

        api.map_get("/ping", || async {
            Ok(Results::text(StatusCode::OK, "pong"))
        })
        .unwrap();
    }

    app.map_get("/outside", || async {
        Ok(Results::text(StatusCode::OK, "outside"))
    })
    .unwrap();

    let response = app.handle(request("GET", "/api/ping")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let response = app.handle(request("GET", "/outside")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn global_middleware_wraps_group_middleware() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut app = WebApplication::builder().build();

    let global_log = log.clone();
    app.use_middleware(move |context, next| {
        let global_log = global_log.clone();

        async move {
            global_log.lock().unwrap().push("global before");
            let response = next.run(context).await?;
            global_log.lock().unwrap().push("global after");
            Ok(response)
        }
    });

    {
        let mut api = app.group("/api");
        let group_log = log.clone();

        api.use_middleware(move |context, next| {
            let group_log = group_log.clone();

            async move {
                group_log.lock().unwrap().push("group before");
                let response = next.run(context).await?;
                group_log.lock().unwrap().push("group after");
                Ok(response)
            }
        });

        api.map_get("/ping", || async {
            Ok(Results::text(StatusCode::OK, "pong"))
        })
        .unwrap();
    }

    let response = app.handle(request("GET", "/api/ping")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "global before",
            "group before",
            "group after",
            "global after"
        ]
    );
}

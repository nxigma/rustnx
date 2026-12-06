use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode};
use http_body_util::Full;
use rustnx_web::{
    EndpointFilter, EndpointFilterContext, FilterFuture, FilterNext, FromBody, FromRoute,
    MiddlewareService, Next, RequestContext, Results, WebApplication, WebResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn json_request(method: &str, uri: &str, body: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

fn raw_request(method: &str, uri: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

fn body_json(response: &WebResponse) -> Value {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap()
}

fn body_text(response: &WebResponse) -> String {
    let bytes = response.body().as_bytes().cloned().unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[derive(Debug, Deserialize, Serialize)]
struct CreateProduct {
    name: String,
    price: u32,
}

struct ScopedAuditFilter {
    tag: &'static str,
    trace: Arc<Mutex<Vec<String>>>,
}

impl EndpointFilter for ScopedAuditFilter {
    fn invoke(&self, context: EndpointFilterContext, next: FilterNext) -> FilterFuture {
        let trace = self.trace.clone();
        let tag = self.tag;
        Box::pin(async move {
            trace.lock().unwrap().push(format!("service:{tag}:before"));
            let response = next.run(context).await?;
            trace.lock().unwrap().push(format!("service:{tag}:after"));
            Ok(response)
        })
    }
}

#[tokio::test]
async fn endpoint_filters_inherit_order_and_can_inspect_and_mutate_arguments() {
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut builder = WebApplication::builder();

    let di_trace = trace.clone();
    builder.services().add_scoped(move |_| {
        Ok(ScopedAuditFilter {
            tag: "di",
            trace: di_trace.clone(),
        })
    });

    let mut app = builder.build();

    {
        let mut api = app.group("/api");
        let group_trace = trace.clone();
        api.add_endpoint_filter(move |ctx, next| {
            let group_trace = group_trace.clone();
            async move {
                group_trace.lock().unwrap().push("group:before".to_string());
                let res = next.run(ctx).await?;
                group_trace.lock().unwrap().push("group:after".to_string());
                Ok(res)
            }
        });

        let mut v1 = api.group("/v1");
        v1.add_endpoint_filter_service::<ScopedAuditFilter>();

        let route_trace = trace.clone();
        v1.map_post(
            "/products/:code",
            |FromRoute(code): FromRoute<String>, FromBody(product): FromBody<CreateProduct>| async move {
                Results::json(
                    StatusCode::CREATED,
                    &json!({
                        "code": code,
                        "name": product.name,
                        "price": product.price,
                    }),
                )
            },
        )
        .unwrap()
        .add_endpoint_filter(move |mut ctx, next| {
            let route_trace = route_trace.clone();
            async move {
                route_trace.lock().unwrap().push("route:before".to_string());
                assert_eq!(ctx.arguments_len(), 2);

                if let Some(code) = ctx.argument_mut::<FromRoute<String>>(0) {
                    code.0 = code.0.to_uppercase();
                }
                if let Some(body) = ctx.argument_mut::<FromBody<CreateProduct>>(1) {
                    body.0.name = body.0.name.trim().to_string();
                }

                let res = next.run(ctx).await?;
                route_trace.lock().unwrap().push("route:after".to_string());
                Ok(res)
            }
        });
    }

    let response = app
        .handle(json_request(
            "POST",
            "/api/v1/products/prd-9",
            r#"{"name":"  Sensor Pro  ","price":250}"#,
        ))
        .await;

    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        body_json(&response),
        json!({
            "code": "PRD-9",
            "name": "Sensor Pro",
            "price": 250,
        })
    );
    assert_eq!(
        *trace.lock().unwrap(),
        vec![
            "group:before",
            "service:di:before",
            "route:before",
            "route:after",
            "service:di:after",
            "group:after",
        ]
    );

    // Binding failure happens BEFORE endpoint filters run
    trace.lock().unwrap().clear();
    let bad_body = app
        .handle(json_request(
            "POST",
            "/api/v1/products/prd-9",
            r#"{"name":"Sensor","price":"invalid"}"#,
        ))
        .await;
    assert_eq!(bad_body.status(), StatusCode::BAD_REQUEST);
    assert!(trace.lock().unwrap().is_empty());
}

#[tokio::test]
async fn endpoint_filter_can_short_circuit_without_running_handler() {
    let handler_ran = Arc::new(AtomicBool::new(false));
    let mut app = WebApplication::builder().build();

    let flag = handler_ran.clone();
    app.map_get("/blocked", move || {
        let flag = flag.clone();
        async move {
            flag.store(true, Ordering::SeqCst);
            Results::text(StatusCode::OK, "allowed")
        }
    })
    .unwrap()
    .add_endpoint_filter(|_ctx, _next| async {
        Ok(Results::text(StatusCode::FORBIDDEN, "blocked by filter"))
    });

    let blocked = app.handle(raw_request("GET", "/blocked")).await;
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_text(&blocked), "blocked by filter");
    assert!(!handler_ran.load(Ordering::SeqCst));
}

struct RequestSequence(usize);

struct ScopedHeaderMiddleware {
    seq: Arc<RequestSequence>,
}

impl MiddlewareService for ScopedHeaderMiddleware {
    fn invoke(&self, context: RequestContext, next: Next) -> rustnx_web::router::BoxFuture {
        let seq = self.seq.0;
        Box::pin(async move {
            let mut response: WebResponse = next.run(context).await?;
            response.headers_mut().insert(
                "x-request-seq",
                HeaderValue::from_str(&seq.to_string()).unwrap(),
            );
            Ok(response)
        })
    }
}

#[tokio::test]
async fn service_middleware_resolves_scoped_dependencies_per_request() {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut builder = WebApplication::builder();

    let seq_counter = counter.clone();
    builder.services().add_scoped(move |_| {
        let id = seq_counter.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(RequestSequence(id))
    });
    builder.services().add_scoped(|ctx| {
        Ok(ScopedHeaderMiddleware {
            seq: ctx.get::<RequestSequence>()?,
        })
    });

    let mut app = builder.build();
    app.use_service_middleware::<ScopedHeaderMiddleware>();
    app.map_get("/ping", || async {
        Ok::<_, rustnx_web::WebError>(Results::text(StatusCode::OK, "pong"))
    })
    .unwrap();

    let first = app.handle(raw_request("GET", "/ping")).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["x-request-seq"], "1");

    let second = app.handle(raw_request("GET", "/ping")).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(second.headers()["x-request-seq"], "2");
}

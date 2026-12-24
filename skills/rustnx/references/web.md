# Web API

Module: `rustnx::web` (enable the `web` feature, on by default).

Canonical docs: `docs/routing.md`, `docs/static-files.md`, `docs/route-groups.md`, `docs/declarative-binding.md`, `docs/http-context.md`, `docs/middleware.md`, `docs/responses.md`, `docs/exception-handling.md`, `docs/endpoint-filters.md`, `docs/cors.md`, `docs/forwarded-headers.md`, `docs/rate-limiting.md`.

## Routes

```rust
use rustnx::web::{FromRoute, Results, StatusCode, WebApplication};

let mut app = WebApplication::builder().build();

app.map_get("/", || async { Results::text(StatusCode::OK, "ok") })?;
app.map_get("/users/:id", |FromRoute(id): FromRoute<u64>| async move {
    Results::text(StatusCode::OK, format!("user {id}"))
})?;
app.map_get("/files/*path", |FromRoute(path): FromRoute<String>| async move {
    Results::text(StatusCode::OK, path)
})?;
```

- Methods: `map_get`, `map_post`, `map_put`, `map_patch`, `map_delete`, `map_head`, `map_options`.
- `:name` captures one segment; `*rest` captures the trailing path. Percent-encoded values are decoded; malformed encoding or invalid UTF-8 returns 400.
- Unknown path: 404 Problem Details. Wrong method on a known path: 405 with `Allow`.
- `HEAD` uses an explicit route or falls back to `GET` without the body; `OPTIONS` returns 204 with `Allow` unless mapped.
- Registration returns `Result`; use `?`.

## Endpoint Trait

```rust
use rustnx::web::{Endpoint, Results, WebApplication, WebResult};

struct CatalogEndpoints;

impl Endpoint for CatalogEndpoints {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        let mut group = app.group("/catalog");
        group.with_tags(["Catalog"]);
        group.map_get("/items", || async { Results::ok() })?;
        Ok(())
    }
}

app.map_endpoint(CatalogEndpoints)?;
app.map_endpoints([CatalogEndpoints])?;
```

## Route Groups

`app.group("/api")` returns a `RouteGroup`; nested groups join paths (`/api` + `/v1` + `/users/:id`).

- Scoped middleware, endpoint filters, CORS, rate limiting, and metadata apply only inside the group.
- Inheritance: the most specific summary/description wins. Tags merge outer-to-inner without duplicates. `produces*` deduplicates by status with the most specific entry winning. Metadata inherits by key and is overridable.

## Declarative Extractors

Handlers accept up to 8 extractors in any order.

| Extractor | Source | Accepted types |
| --- | --- | --- |
| `FromRoute<T>` | Path parameters | Scalar, `(A, B)` tuple, or `Deserialize` struct/enum |
| `FromQuery<T>` | Query string | `Deserialize` struct or map; supports `Option`, scalars, `+` spaces, repeated `Vec<T>` |
| `FromBody<T>` | JSON body | Any `DeserializeOwned`; requires `application/json` or `application/*+json`, else 415 |
| `FromHeader<T>` | Headers | `Deserialize` struct; field names match case-insensitively |
| `FromServices<T>` | Scoped DI | Registered `Arc<T>` |
| `FromServicesArc<dyn T>` | Scoped DI | Registered trait object |
| `CancellationToken` | Request lifecycle | Cooperative cancellation |
| `RequestContext` | Full request | Methods, headers, body, query, items |

Rules:

- At most one `FromBody<T>` per handler; duplicates fail at registration.
- Binding failures return 400 RFC 9457 Problem Details.
- `FromServices<T>` requires prior registration. Trait objects use `arc` registration and `FromServicesArc`.
- Use `FromBody<T>` for nested payloads; complex nested parameter types are unsupported in query/header/route binding.

## Responses

`Results` helpers return `WebResponse` or `WebResult<WebResponse>`; both implement `IntoResponse`.

| Helper | Result |
| --- | --- |
| `Results::ok()` | 200 empty |
| `Results::no_content()` | 204 empty |
| `Results::not_modified()` | 304 empty |
| `Results::status(code)` | Given status, empty |
| `Results::text(code, body)` | `text/plain; charset=utf-8` |
| `Results::html(code, body)` | `text/html; charset=utf-8` |
| `Results::json(code, &value)` | `application/json; charset=utf-8` |
| `Results::created(location, &value)` | 201 + `Location` + JSON |
| `Results::not_found(detail)` / `bad_request(detail)` | Problem Details |
| `Results::problem(code, title, detail)` | RFC 9457 `application/problem+json` |
| `Results::problem_details(problem)` | Structured extensions |
| `Results::validation_problem(errors, title, status)` | 400 with `errors` map |
| `Results::bytes(code, body, content_type)` | Buffered bytes with explicit content type |
| `Results::stream(stream, code, content_type)` | Streamed body |
| `Results::stream_with_headers(stream, code, content_type, headers)` | Streamed body with extra headers |
| `Results::sse(stream)` | SSE from any `Stream<Item = T>` where `T: IntoSseEvent` |
| `Results::sse_from_broadcast(receiver)` | SSE from a Tokio broadcast receiver |
| `Results::sse_from_mpsc(receiver)` | SSE from a Tokio mpsc receiver |

SSE helpers set `text/event-stream; charset=utf-8`, `Cache-Control: no-cache`, and
`X-Accel-Buffering: no`. Chain `.with_event_name("log")`,
`.with_keep_alive(Duration::from_secs(15))`, and
`.with_cancellation(context.cancellation_token().clone())`; keep-alive uses SSE comments.
`SseEvent` supports text, JSON, comments, event names, IDs, and retry delays. Tokio channel sources
use the dedicated `Results::sse_from_*` constructors; `Results::sse` accepts generic `Stream`
sources. Without `.with_cancellation(...)`, end the source on request cancellation.

`ProblemDetails::new(status, title)` supports `.with_type`, `.with_detail`, `.with_instance`, and `.with_extension(key, value)`.

```rust
use rustnx::web::StatusCode;
use rustnx::web::ProblemDetails;

app.map_get("/conflict", || async {
    ProblemDetails::new(StatusCode::CONFLICT, "Already exists")
        .with_detail("Warehouse WH-01 is registered.")
        .with_extension("code", "WAREHOUSE_EXISTS")
})?;
```

## Static Files and Assets

Filesystem roots:

```rust
app.map_static("/assets", "./public")?;
// GET /assets/app.js, GET /assets/ -> public/index.html
```

In-memory or embedded assets:

```rust
use rustnx::web::{Asset, AssetProvider};

struct Assets;

impl AssetProvider for Assets {
    fn get(&self, path: &str) -> Option<Asset> {
        match path {
            "index.html" => Some(Asset::from_static(include_bytes!("../public/index.html"))),
            _ => None,
        }
    }
}

app.map_assets("/assets", Assets)?;
app.map_fallback_to_file("index.html", Assets)?;
```

- Both APIs are on `WebApplication` and `RouteGroup`; group prefixes apply.
- Asset keys are relative (no leading `/`); directories resolve to `index.html`.
- Responses include inferred `Content-Type` and `Content-Length`; use
  `Asset::with_content_type(...)` to override and `Asset::with_cache_control(...)`
  for a per-asset policy. `HEAD` returns headers without a body.
- Asset responses send an `ETag` from SHA-256 and default to
  `Cache-Control: no-cache`; `map_static` sends a weak size/mtime `ETag` plus
  `Last-Modified`. `If-None-Match` / `If-Modified-Since` return `304 Not
  Modified` for `GET`/`HEAD`.
- Use `Asset::fingerprint()` / `fingerprinted_path("js/app.js")` to build
  content-fingerprinted URLs; matching paths are served immutable
  (`IMMUTABLE_CACHE_CONTROL`) unless the asset sets its own cache policy.
  `with_sha256` / `with_last_modified` avoid per-request hashing and add
  `Last-Modified`. `map_static` does not support fingerprinted URLs.
- `map_static` canonicalizes the root at registration and rejects traversal or
  symlink escapes. `map_fallback_to_file` resolves the fallback asset at
  registration.
- Register SPA fallback after API/asset routes. It preserves an existing `GET`
  route at the group root; do not combine it with `map_assets("/", ...)`.
- Optional adapters: enable facade features `rust-embed` / `include-dir` and use
  `Assets` directly or `rustnx::web::assets::IncludeDirAssets::new(&ASSETS)`.
  `rust-embed` uses build-time digest/mtime; `include_dir` borrows static bytes
  and caches digests on first use.
- No range requests or precompressed variants yet.

## Endpoint Metadata

`RouteHandlerBuilder` / `RouteGroup` support:

- `.with_name("GetItem")` (unique across the app)
- `.with_summary(...)`, `.with_description(...)`, `.with_tag(...)`, `.with_tags([...])`
- `.produces(status)`, `.produces_with_content_type(...)`, `.produces_schema::<T>(status)`, `.produces_typed::<T>(status, content_type)`, `.produces_problem(status)`
- `.with_metadata(key, value)`, `.with_metadata_map(...)`, `.with_typed_metadata(value)`

Inspect with `app.metadata(&Method::GET, "/items")` and `app.endpoints()`.

## Middleware

Global middleware runs on every request, including 404 and 405, in registration order.

```rust
app.use_middleware(|context, next| async move {
    let response = next.run(context).await?;
    Ok(response)
});
```

DI-resolved middleware implements `MiddlewareService`:

```rust
use std::sync::Arc;
use rustnx::web::{MiddlewareService, Next, RequestContext, router::BoxFuture};

struct TenantMiddleware {
    resolver: Arc<TenantResolver>,
}

impl MiddlewareService for TenantMiddleware {
    fn invoke(&self, context: RequestContext, next: Next) -> BoxFuture {
        let resolver = Arc::clone(&self.resolver);
        Box::pin(async move {
            if let Some(tenant) = context.header("x-tenant-id") {
                context.insert_item("tenant", resolver.normalize(tenant));
            }
            next.run(context).await
        })
    }
}

builder.services().add_scoped(|_| Ok(TenantMiddleware { resolver: Arc::new(TenantResolver) }));
app.use_service_middleware::<TenantMiddleware>();
```

Short-circuit by returning a response without calling `next.run(context)`. Groups expose the same methods.

## Endpoint Filters

Filters run only after a route matches and `From*` values are bound. They can mutate typed arguments or short-circuit.

```rust
app.map_post("/products", create_product)?
    .add_endpoint_filter(|mut ctx, next| async move {
        if let Some(body) = ctx.argument_mut::<FromBody<CreateProduct>>(0) {
            body.0.name = body.0.name.trim().to_string();
        }
        next.run(ctx).await
    });
```

Reusable filters implement `EndpointFilter` and register with `add_endpoint_filter_service::<F>()`. Order: parent group, nested groups, route, handler.

## Context

`RequestContext` exposes `method()`, `path()`, `query()`, `header(name)`, `body()`, `json::<T>()`, `items`, and per-request state. `CancellationToken` is cancelled on request timeout and shutdown; stop long-lived streams on it to keep graceful drain prompt.

## Server Options

```rust
use std::time::Duration;
use rustnx::web::WebApplication;

let mut builder = WebApplication::builder();
builder.configure_server(|server| {
    server.max_body_size_bytes = 2 * 1024 * 1024;
    server.header_read_timeout = Some(Duration::from_secs(10));
    server.body_read_timeout = Some(Duration::from_secs(30));
    server.max_connections = Some(10_000);
    server.request_timeout = Some(Duration::from_secs(60));
    server.shutdown_drain_timeout = Some(Duration::from_secs(10));
});
```

## Cross-Cutting Middleware

```rust
let mut builder = WebApplication::builder();
builder.add_cors(|cors| {
    cors.add_default_policy(|policy| {
        policy.with_origins(["https://app.example.com"])
            .with_methods(["GET", "POST"])
            .with_headers(["Authorization", "Content-Type"]);
    });
});
builder.configure_forwarded_headers(|forwarded| {
    // Trusted proxy/CIDR configuration.
});
builder.add_rate_limiter(|limiters| {
    // Default and named policies.
});

let mut app = builder.build();
app.use_cors();
app.use_forwarded_headers();
app.use_rate_limiter();
```

Limits per plan: `RateLimitPolicy::per_claim("plan")` (import `rustnx::auth::ClaimRateLimitExt`) `.limit("free", TokenBucketLimiter::per_minute(60)).limit("pro", TokenBucketLimiter::per_minute(1_000)).fallback(TokenBucketLimiter::per_minute(10))`; one bucket per user within a plan, `RateLimit-Policy` / `RateLimit` headers name the plan. Put `use_authentication()` before `use_rate_limiter()`. For a tier that is not a claim, use `RateLimitPolicy::per_tier(|ctx| ...)` and `.partition_by(|ctx| ...)`; do not encode the plan into `with_partition_key` strings.

Route/group overrides: `.require_cors()`, `.require_cors_policy("PartnerOnly")`, `.disable_cors()`, `.require_rate_limiting()`, `.require_rate_limiting_policy("Strict")`, `.disable_rate_limiting()`.

See the canonical docs for CORS credential rules, forwarded-header trust, and limiter options.

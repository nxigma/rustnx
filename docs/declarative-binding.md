# Declarative Binding (`From*`)

Handlers can declare up to 8 typed extractors (`FromRoute`, `FromQuery`, `FromBody`, `FromHeader`, `FromServices`) in any order to bind request data and services directly into function parameters.

## Available Extractors

| Extractor | Source | Supported Rust Types |
|---|---|---|
| `FromRoute<T>` | URL route parameters | Single scalar (`String`, `u64`, `bool`, `enum`), tuple `(A, B)`, or `#[derive(Deserialize)]` struct |
| `FromQuery<T>` | URL query string | `#[derive(Deserialize)]` struct or map (`Option<T>`, scalars, `+` spaces, repeated `Vec<T>`) |
| `FromBody<T>` | JSON request payload | Any `DeserializeOwned` type; requires `application/json` or `application/*+json` (`415` otherwise) |
| `FromHeader<T>` | HTTP request headers | `#[derive(Deserialize)]` struct (case-insensitive `#[serde(rename = "If-Match")]` or `snake_case` -> hyphenated header fallback) |
| `FromServices<T>` | Scoped DI container | Resolves `Arc<T>` from the per-request `ServiceProvider` |
| `FromServicesArc<dyn Trait>` | Scoped DI container | Resolves trait-object `Arc<dyn Trait>` registered via `add_*_arc` |
| `CancellationToken` | Request lifecycle | Clones the per-request cooperative cancellation token |
| `RequestContext` | Full HTTP context | Accesses raw request properties, `items`, and lifecycle hooks |

## Example

```rust
use rustnx::web::StatusCode;
use serde::Deserialize;
use rustnx::web::{
    FromBody, FromHeader, FromRoute, FromServices, Results, WebResponse, WebResult,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateWarehouse {
    name: String,
    capacity: u32,
}

#[derive(Deserialize)]
struct WarehouseHeaders {
    #[serde(rename = "If-Match")]
    version: Option<String>,
}

async fn update_warehouse(
    FromRoute(id): FromRoute<String>,
    FromBody(input): FromBody<UpdateWarehouse>,
    FromHeader(headers): FromHeader<WarehouseHeaders>,
    FromServices(repo): FromServices<WarehouseRepo>,
) -> WebResult<WebResponse> {
    repo.update(&id, &input, headers.version.as_deref());
    Results::json(StatusCode::OK, &serde_json::json!({ "id": id }))
}
```

> [!IMPORTANT]
> An endpoint can declare at most one `FromBody<T>` extractor because the HTTP request payload is bound once. Registering duplicate `FromBody` extractors returns an error at startup registration time.

## Structured Binding Errors (RFC 9457)

Invalid route, query, header, or JSON body inputs return `400 Bad Request` (`application/problem+json`) with `type: "https://nxigma.dev/problems/request-binding"`, retaining both the `errors` dictionary and structured `issues`:

```json
{
  "type": "https://nxigma.dev/problems/request-binding",
  "title": "One or more request binding errors occurred.",
  "status": 400,
  "errors": {
    "catalog.variants[1].price": ["invalid type: string \"expensive\", expected u32"]
  },
  "issues": [
    {
      "path": "catalog.variants[1].price",
      "code": "invalid_type",
      "message": "invalid type: string \"expensive\", expected u32"
    }
  ]
}
```

## Automatic Metadata & Imperative Binding

- `FromBody<T>` populates `RouteMetadata::accepts()`, while `FromRoute<T>`, `FromQuery<T>`, and `FromHeader<T>` populate `RouteMetadata::bindings()` for OpenAPI generation.
- Context-style handlers can invoke `ctx.bind_route::<T>()`, `ctx.bind_query::<T>()`, `ctx.bind_headers::<T>()`, and `ctx.bind_body::<T>()` with identical error semantics.

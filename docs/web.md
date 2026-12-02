# TSNX Web (Core)

`crates/web` is the first HTTP slice of the framework. It provides a small
application builder, route registration, request contexts, typed responses,
problem-details errors, and a hyper-based server with graceful shutdown.

## Example

```rust
use http::StatusCode;
use tsnx_web::{Results, WebApplication};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = WebApplication::builder().build();

    app.map_get("/", |_| async {
        Ok(Results::text(StatusCode::OK, "Hello from tsnx-web"))
    })?;

    app.map_get("/hello/:name", |context| async move {
        let name = context.param("name").unwrap_or("world");
        Ok(Results::text(StatusCode::OK, format!("Hello, {name}!")))
    })?;

    app.map_post("/echo", |context| async move {
        let value: serde_json::Value = context.json()?;
        Results::json(StatusCode::OK, &value)
    })?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

Run the bundled example:

```bash
cargo run -p tsnx-web --example hello
```

## Middleware

Register middleware with `use_middleware`. The first middleware registered runs
first and wraps the rest of the pipeline:

```rust
app.use_middleware(|context, next| async move {
    println!("--> {} {}", context.method(), context.path());
    next.run(context).await
});
```

Middleware can short-circuit by returning a response without calling `next`, or
inspect and modify the response returned by `next`. Global middleware also runs
for `404` and `405` responses.

## Routes

- `map_get`, `map_post`, `map_put`, `map_patch`, `map_delete`, `map_head`, and
  `map_options` register handlers.
- `:name` parameters are translated to `matchit` patterns and exposed through
  `RequestContext::param`.
- `*rest` wildcards are also supported.
- Percent-encoded parameter values are decoded; invalid encoding or UTF-8
  returns `400 Bad Request`.
- Unknown paths return `404`; known paths with an unregistered method return
  `405` with an `Allow` header.

## HTTP Behavior

- `HEAD` uses an explicit `HEAD` route when present, otherwise falls back to the
  matching `GET` route. Response bodies are suppressed for `HEAD`.
- `OPTIONS` on a known path returns `204 No Content` with an `Allow` header
  unless an explicit `OPTIONS` route is registered.
- `Allow` headers include `HEAD` for `GET` routes and always include `OPTIONS`.

## Route Groups

`group` prefixes routes and lets you apply middleware to a subset of the
application:

```rust
let mut api = app.group("/api");

api.use_middleware(auth);
api.map_get("/users/:id", get_user)?;
api.group("/v1").map_get("/health", health)?;
```

Group paths are relative. Nested groups inherit the parent prefix, middleware,
and tags. Group middleware applies to routes registered after it on that group.

Groups can carry tags that are applied to every route:

```rust
let mut api = app.group("/api");
api.with_tags(["Api"]);

api.map_get("/items", list_items)?
    .with_tag("Items");
```

Nested groups inherit parent tags, and route tags are merged with group tags
without duplicates.

## Endpoint Modules

Group related routes into an `IEndpoint` implementation and map it with
`map_endpoint` or `map_endpoints`:

```rust
use tsnx_web::{IEndpoint, WebApplication, WebResult};

struct CatalogEndpoints;

impl IEndpoint for CatalogEndpoints {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        let mut catalog = app.group("/catalog");
        catalog.with_tags(["Catalog"]);
        catalog.map_get("/items", list_items)?;
        Ok(())
    }
}

app.map_endpoints([CatalogEndpoints])?;
```

Use `Vec<Box<dyn IEndpoint>>` when the endpoints have different concrete
types.

## Endpoint Metadata

`map_*` returns a `RouteHandlerBuilder` for chainable endpoint metadata:

```rust
app.map_get("/items", list_items)?
    .with_name("ListItems")?
    .with_summary("List all catalog items")
    .with_tags(["Catalog"])
    .produces(StatusCode::OK);
```

- `with_name` must be unique; duplicates return an error.
- `with_tag` adds one tag, while `with_tags` adds multiple. Route tags are
  deduplicated against tags inherited from route groups.
- `produces` records a response status; `produces_with_content_type` also
  records a content type.
- Read metadata with `app.metadata(&Method::GET, "/items")`.

## Request Context

`RequestContext` exposes the method, URI, path, query string, route parameters,
headers, body, and a scoped `ServiceProvider`. `context.json::<T>()` parses the
request body as JSON.

## Responses and Errors

`Results` provides `status`, `text`, `html`, `json`, `created`, and RFC 7807
`problem` helpers. `Results::created(location, &value)` returns `201 Created`
with a `Location` header and JSON body. Handlers return
`WebResult<WebResponse>`; `WebError` maps to problem details with the
appropriate status code.

## Services

The application builder owns a `tsnx_hosting::ServiceCollection`. Handlers
receive a per-request scope, so singleton, scoped, and transient services follow
the same lifetime rules as the hosting crate. Scoped services cannot be resolved
from the root provider, and singleton factories cannot capture scoped services.

Trait-object services can be registered with `add_singleton_arc` and resolved
with `get_arc`:

```rust
services.add_singleton_arc::<dyn Greeter, _>(|_| Ok(Arc::new(EnglishGreeter)));

let greeter = context.services().get_arc::<dyn Greeter>()?;
```

## Known Limitations

- Singleton initialization errors are cached in the per-service `OnceLock`.
  A failed singleton factory is not retried. If retry-on-failure is required,
  switch the cache to `once_cell::sync::OnceCell::get_or_try_init`.

## Scope

This slice intentionally covers routing, middleware, route groups, endpoint
metadata, group metadata, endpoint modules, request handling, DI integration,
and graceful shutdown. Extractors,
OpenAPI generation, and Scalar integration come next.

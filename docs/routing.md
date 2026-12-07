# Routing & Endpoints

`rustnx::web` maps HTTP methods to asynchronous handlers backed by `matchit` route matching and typed endpoint metadata.

## Mapping Routes

`WebApplication` exposes `map_get`, `map_post`, `map_put`, `map_patch`, `map_delete`, `map_head`, and `map_options`:

```rust
use http::StatusCode;
use rustnx::web::{FromRoute, Results, WebApplication};

let mut app = WebApplication::builder().build();

app.map_get("/", || async {
    Results::text(StatusCode::OK, "ok")
})?;

app.map_get("/users/:id", |FromRoute(id): FromRoute<u64>| async move {
    Results::text(StatusCode::OK, format!("user {id}"))
})?;
```

- `:name` segments capture single path parameters; `*rest` captures trailing wildcard segments.
- Percent-encoded route parameters are decoded automatically (`%20`, UTF-8 sequences, `%2F`). Malformed percent-encoding or invalid UTF-8 returns `400 Bad Request` Problem Details.

## HTTP Protocol Behavior

- Unknown paths return `404 Not Found` Problem Details.
- Known paths called with an unregistered method return `405 Method Not Allowed` Problem Details with an `Allow` header.
- `HEAD` uses an explicit `map_head` route if registered; otherwise it falls back to `GET` and strips the response body while preserving headers.
- `OPTIONS` returns `204 No Content` with `Allow` unless an explicit `map_options` route is registered.

## Modular Endpoints (`Endpoint` Trait)

Related routes can be encapsulated in a struct implementing `Endpoint`:

```rust
use http::StatusCode;
use rustnx::web::{Endpoint, Results, WebApplication, WebResult};

struct CatalogEndpoints;

impl Endpoint for CatalogEndpoints {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        let mut catalog = app.group("/catalog");
        catalog.with_tags(["Catalog"]);
        catalog.map_get("/items", || async {
            Results::text(StatusCode::OK, "items")
        })?;
        Ok(())
    }
}

app.map_endpoint(CatalogEndpoints)?;
// Or map a collection: app.map_endpoints([CatalogEndpoints])?;
```

## Endpoint Metadata

Every `map_*` call returns a `RouteHandlerBuilder` for fluent OpenAPI and custom metadata registration:

```rust
app.map_get("/items", list_items)?
    .with_name("ListItems")?
    .with_summary("List all catalog items")
    .with_description("Returns active items in the catalog.")
    .with_tags(["Catalog"])
    .produces_typed::<Vec<ItemDto>>(StatusCode::OK, "application/json")
    .produces_problem(StatusCode::BAD_REQUEST)
    .with_metadata("team", String::from("platform"))
    .with_typed_metadata(RateLimitTier::Standard);
```

- `with_name` enforces uniqueness across the application.
- `produces`, `produces_with_content_type`, `produces_schema::<T>`, `produces_typed::<T>`, and `produces_problem` deduplicate by status code so the most specific entry wins.
- Inspect route metadata via `app.metadata(&Method::GET, "/items")` or enumerate all endpoints via `app.endpoints()`.

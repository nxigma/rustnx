# Pitfalls and Review Checklist

Use this before finishing a RustNX change.

## Features and Imports

- Missing feature: `auth`, `data-sqlite`, `openapi`, or `health-checks` APIs only exist when enabled on `rustnx`.
- `data-postgres` and `data-mysql` replace `data-sqlite`; enable the backend you actually deploy.
- `openapi-scalar` implies `openapi`; `map_scalar` is unavailable without it.
- Import extension traits explicitly (`AuthServiceCollectionExt`, `OpenApiRouteExt`, `HealthChecksWebApplicationExt`, `DataServiceCollectionExt`). Methods on builders live in those traits.
- `FromServices<T>` and `FromServicesArc<dyn T>` resolve `Arc` values; register the concrete type or trait object first.

## Registration

- Every `map_*`, `api_*`, `group`, `map_openapi`, `map_health_checks*`, and `map_endpoint(s)` returns `Result`; forgetting `?` silently drops errors.
- Register services before `builder.build()`. `WebApplication::build()` is infallible; `HostApplicationBuilder::build()` returns `Result`.
- `WebApplication::run(self, addr)` consumes the app. Use `app.handle(request)` in tests, or clone the needed state before running.
- Register middleware before routes when order matters; global middleware runs in registration order, including 404/405.
- A route with authorization metadata must have `use_authentication()` and `use_authorization()` attached, otherwise it fails closed at request time.

## Handlers and Binding

- At most one `FromBody<T>` per handler; a second one fails at registration.
- `Results::text`, `Results::ok`, etc. return `WebResponse`. `Results::json`, `Results::created`, and `Results::problem` return `WebResult<WebResponse>`. Both implement `IntoResponse`; do not wrap twice.
- `FromBody` requires `application/json` or `application/*+json`; otherwise the request gets 415.
- Complex nested types in `FromQuery`/`FromHeader`/`FromRoute` are unsupported; use `FromBody<T>`.
- Route parameters are percent-decoded. Invalid encoding returns 400, not 404.
- `RequestContext::json::<T>()` consumes the body; do not pair it with `FromBody<T>`.

## Data

- `DataError` does not implement `From` for `WebError`. Map it to Problem Details or an `IntoResponse` error type instead of `?` in a `WebResult` handler.
- `add_db_context` needs the context type (`::<AppDb>`, `::<DbContext>`, or `::<()>`); without it the call does not compile.
- `order_by` takes a typed column (`Order::TOTAL`); `try_order_by("name", Order::Asc)` validates run-time names and returns `DataError::InvalidEntity` for unmapped ones.
- On SQLite, `bool` entity fields cannot be loaded through `sqlx::Any`; use `i64` flags or `Option<i64>` timestamps.
- Values an interceptor sets in `before_save` are saved but not copied back into your entity structs; reload to read them.
- A global filter using `f.require::<T>()` fails the query until `set_filter_value(T)` is called on the context.
- A `save_changes()` update/delete that affects zero rows returns `DataError::ConcurrencyConflict`.
- Do not run concurrent `unit_of_work` scopes on the same `&DbContext`; use `unit_of_work_new`.
- Unshared `sqlite::memory:` forces one connection; do not raise `max_connections` and expect shared state.
- Migrations are fail-closed on checksum mismatch, missing applied migrations, and out-of-order pending migrations. Do not edit applied SQL files.
- `include_migrations!()` needs `use rustnx::data as rustnx_data;` in scope when depending only on `rustnx`.

## OpenAPI

- `map_*` routes do not capture schemas. Use `api_*` or register types explicitly.
- Strict mode fails startup/export on undocumented schemas; fix or exclude routes deliberately.
- Two Rust types with the same component name fail by default; rename or configure the conflict policy.
- Mounted Scalar routes are excluded automatically; custom manual docs routes are not.

## Auth and HTTP Edge Cases

- HS256 secrets must be at least 32 bytes.
- `allow_any_origin()` cannot be combined with `allow_credentials()`; it fails validation.
- Compare API keys with `constant_time_eq`, never `==`.
- Forwarded headers are only trusted for configured proxies; otherwise client IP/scheme stays the socket value.
- Rate-limit partitions are bounded; custom partition keys are attacker-controlled unless derived from trusted data.

## Repository Checks

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- Update the matching `docs/*.md`, `llms.txt` when navigation changes, and `CHANGELOG.md` for behavior changes.

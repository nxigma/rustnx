# RustNX v0.13.0 Roadmap — Native Database Types & Driver Dispatch

- **Status:** Implemented in 0.13.0
- **Date:** 2026-12-20
- **Scope:** `rustnx-data`, `rustnx-data-macros`, CI (data-only)
- **Design:** [ADR 0002](./decisions/0002-ef-core-style-data-model-and-typed-queries.md); follows the [v0.12.0 roadmap](./roadmap-v0.12.0.md)

## Summary

0.12.0 gave `rustnx-data` an EF Core-style model and typed queries, but every query still goes through `sqlx::AnyPool`, which binds and decodes only primitives. 0.13.0 replaces it with one pool per driver, so columns can use the database's real types (PostgreSQL `UUID`, `TIMESTAMPTZ`, `JSONB`, `NUMERIC`, and their MySQL and SQLite counterparts), and adds value conversion for domain types (`OrderId(i64)`, string enums, external types).

ADR 0002's 0.13.0 phase is split in three releases, so each stays reviewable and relations ship without waiting for migration generation:

| Release | Scope |
|---|---|
| **0.13.0** (this roadmap) | Driver-specific pools, rows, and binding; `DbValue` and `ValueConverter`; native types behind features; PostgreSQL and MySQL in CI. |
| **0.14.0** | Relations in queries: `include` / `then_include` with split queries, navigations in projections (`Order::CUSTOMER.then(Customer::NAME)`), correlated aggregates (`Order::ITEMS.sum(..)`). |
| **0.15.0** | Model snapshots and schema diffing that generate migrations (`rustnx db migrations add`), using the store types recorded in 0.13.0. |

## Goals

- Round-trip native types faithfully on PostgreSQL, MySQL, and SQLite, including in filters, upserts, set-based writes, and concurrency tokens.
- Let domain types be columns without hand-written conversions at every call site.
- Run the data test suite against all three databases in CI.
- Keep the 0.12 query, tracking, interceptor, filter, transaction, and migration behavior unchanged.
- Concentrate the breaking changes of the driver switch in this release.

## Non-goals (0.13.0)

- `include`, navigations in projections, lazy loading (0.14.0).
- Model snapshots and migration generation (0.15.0).
- Values set by interceptors flowing back into caller-held entity structs (a Rust ownership limit, not a driver issue).
- New databases (SQL Server, Oracle) or a driver plug-in API.
- Compile-time checked raw SQL (`sqlx::query!`).

## New dependencies (need approval)

Each is optional, behind a `rustnx-data` feature (also exposed on `rustnx` as `data-<feature>`), and enables the matching `sqlx` and `sea-query` features:

| Feature | Crate | In `Cargo.lock` today | Rust types |
|---|---|---|---|
| `uuid` | `uuid` 1 | no | `Uuid` |
| `chrono` | `chrono` 0.4 | no | `DateTime<Utc>`, `NaiveDateTime`, `NaiveDate`, `NaiveTime` |
| `time` | `time` 0.3 | yes | `OffsetDateTime`, `PrimitiveDateTime`, `Date`, `Time` |
| `decimal` | `rust_decimal` 1 | no | `Decimal` |
| `json` | `serde_json` 1 | yes | `serde_json::Value`, `Json<T: Serialize + DeserializeOwned>` |

Binding stays in-crate (one small binder per driver over `sea_query::Value`, as `bind_any_query` does today), so `sea-query-binder` is not needed. `sqlx-postgres`, `sqlx-mysql`, and `sqlx-sqlite` are already in the lockfile.

## Design decisions

### D1. `DbPool` dispatches to a driver pool

`DbPool` becomes an enum over `sqlx::SqlitePool`, `PgPool`, and `MySqlPool`, each behind its existing feature (`sqlite`, `postgres`, `mysql`). The backend is chosen from the connection string, as today. The `any` feature of `sqlx` and `install_default_drivers` are removed.

- Statements are still built with `sea-query` for the pool's backend.
- Each driver gets a binder from `sea_query::Value` to its native argument types, so `Value::Uuid`, `Value::ChronoDateTimeUtc`, `Value::Decimal`, and `Value::Json` bind as the database's own types instead of strings.
- Transactions hold the driver's `Transaction`; savepoints, auto savepoints, nested units of work, and poisoning keep their behavior.
- `DbPool::inner() -> &AnyPool` is replaced by `as_sqlite()`, `as_postgres()`, and `as_mysql()` returning `Option<&Pool<DB>>` for raw `sqlx` access.

### D2. `DbRow` replaces `AnyRow`

`Entity::from_row` and `FromRow` take a `&DbRow`, an enum over the driver rows, with `row.get::<T>("column")` / `row.get_at::<T>(index)` for `T: DbValue`. Decoding happens with the driver's own types, which also fixes 0.12's SQLite `bool` gap (the `Any` driver decoded SQLite booleans as integers).

Entities and DTOs from the derives change inside the macro. Hand-written `impl Entity` must change `from_row(&AnyRow)` to `from_row(&DbRow)`; this is the main breaking change and gets a migration guide.

### D3. `DbValue` is the column type contract

```rust
pub trait DbValue: Sized + Send + Sync + 'static {
    /// The `sea_query::Value` used to bind and compare it.
    fn to_value(&self) -> Value;
    /// Decodes it from a row column of any supported driver.
    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self>;
    /// Store type for model metadata (`ColumnType::Uuid`, `ColumnType::Decimal(p, s)`, ...).
    fn column_type() -> ColumnType;
}
```

- Implemented for the primitives, `Option<T>`, and each feature type above.
- `Column<E, T>` requires `T: DbValue`; comparisons, `UpdateSetters::set`, and aggregates bind through `to_value`, so a converted type is compared in its stored form.
- `ColumnMetadata` records `column_type` (plus `max_length` / `precision` / `scale`), which 0.15.0 diffs to generate migrations.

### D4. Domain types: `#[derive(DbValue)]` and `ValueConverter`

EF Core's `HasConversion` has two forms here:

- **Types you own** derive `DbValue`:
  - newtypes: `#[derive(DbValue)] struct OrderId(i64);` stores the inner type;
  - unit enums: `#[derive(DbValue)] #[db_value(rename_all = "snake_case")] enum Status { New, Paid }` stores a string (`#[db_value(repr = i32)]` stores the discriminant).
- **Types you don't own** (the orphan rule forbids `impl DbValue for url::Url`) use a `ValueConverter`:

  ```rust
  pub trait ValueConverter: Send + Sync + 'static {
      type Model;
      type Provider: DbValue;
      fn to_provider(model: &Self::Model) -> Self::Provider;
      fn from_provider(provider: Self::Provider) -> Result<Self::Model>;
  }
  ```

  applied with `#[column(converter = UrlAsText)]` on the field. The derive then generates the column constant as `Column<E, Converted<UrlAsText>>`, so queries still type-check against `Url` values.

### D5. Type mapping per backend

| Rust | PostgreSQL | MySQL | SQLite |
|---|---|---|---|
| `bool` | `BOOLEAN` | `TINYINT(1)` / `BOOL` | `INTEGER` (0/1) |
| `Uuid` | `UUID` | `BINARY(16)` or `CHAR(36)` | `TEXT` or `BLOB` |
| `DateTime<Utc>` / `OffsetDateTime` | `TIMESTAMPTZ` | `DATETIME(6)` (UTC) / `TIMESTAMP` | `TEXT` (RFC 3339) |
| `Decimal` | `NUMERIC(p, s)` | `DECIMAL(p, s)` | `TEXT` |
| `Json<T>` / `serde_json::Value` | `JSONB` | `JSON` | `TEXT` |

Where a backend offers two encodings (MySQL and SQLite `Uuid`), the default follows `sqlx`'s, and the column can pick the other with a converter. Every cell is covered by a round-trip test (D6).

### D6. One test suite, three databases

- CI adds PostgreSQL 16 and MySQL 8 service containers to the `check` job.
- The data tests take their connection from `RUSTNX_TEST_DATABASES` (for example `sqlite,postgres,mysql`) and `DATABASE_URL_POSTGRES` / `DATABASE_URL_MYSQL`; without them they run on in-memory SQLite only, so local runs need no Docker.
- Existing suites (`data.rs`, `typed_queries.rs`, `writes.rs`, `interceptors.rs`, ...) move to a shared harness that creates an isolated schema or database per test and runs on each configured backend.
- A new `native_types.rs` covers D5 per backend: round trip, `NULL`, filters, ordering, `upsert`, `execute_update`, and a timestamp concurrency token.

## Milestones

### Phase 0 — Sign-off (0.5 day)

- Approve the dependency table and D1–D6; record the 0.13 / 0.14 / 0.15 split in ADR 0002 and the README.

Acceptance: this roadmap is `Accepted` and linked from the README; ADR 0002 lists the split.

### Phase 1 — CI databases and a multi-backend harness, still on `AnyPool` (2–3 days)

- PostgreSQL and MySQL services in CI; the test harness of D6.
- Run the existing 0.12 suites on all three backends before changing the driver layer, and fix or document the backend differences this finds (placeholder styles, `ON CONFLICT` vs `ON DUPLICATE KEY`, savepoint and lock behavior, error codes for conflicts).

Acceptance: CI runs the data suites on SQLite, PostgreSQL, and MySQL and they pass; local `cargo test` still needs no database server.

### Phase 2 — Driver pools, rows, and binders (4–5 days)

- `DbPool` enum, per-driver binders, `DbRow`, driver transactions (D1, D2); `sqlx::Any` removed from `context.rs`, `query.rs`, `projection.rs`, `backend.rs`, `migration.rs`, and the derives.
- `Migrator`, `SchemaManager`, the migration lock (advisory lock, `GET_LOCK`, `BEGIN IMMEDIATE`), `DatabaseHealthCheck`, and the `rustnx db` CLI on the new pool.
- `as_sqlite` / `as_postgres` / `as_mysql`.

Acceptance: every existing test passes on all three backends with no `AnyPool` left; the SQLite `bool` regression test passes; migration locking tests pass per backend.

### Phase 3 — `DbValue` and the derives (2–3 days)

- `DbValue` for primitives and `Option<T>` (D3); `Column<E, T: DbValue>`; derive-generated `from_row` and `to_values` through `DbValue`; `FromRow` and tuple projections on `DbRow`.
- `ColumnType` in `ColumnMetadata`, filled from `DbValue::column_type` and the configured facets.
- `trybuild`: a field type without `DbValue` reports which trait is missing.

Acceptance: entities with `bool`, integers, floats, strings, bytes, and `Option`s round-trip on all backends; a hand-written `Entity` written against `DbRow` compiles and queries.

### Phase 4 — Native types behind features (3–4 days)

- `uuid`, `chrono`, `time`, `decimal`, `json` features (dependency table) with `DbValue` impls and the D5 mapping; `Json<T>` wrapper for typed JSON documents.
- `native_types.rs` per backend; aggregates over `Decimal` return `Decimal`.

Acceptance: every D5 cell round-trips, filters, orders, upserts, and works as a concurrency token where meaningful; `cargo test --workspace --all-features` and the MSRV check pass with all features.

### Phase 5 — Domain types (2–3 days)

- `#[derive(DbValue)]` for newtypes and unit enums (`rename_all`, `rename`, `repr`), `ValueConverter`, `#[column(converter = ..)]`, and `Converted<C>` columns (D4).
- Model validation: a converter whose provider type does not match the configured facets fails the build.

Acceptance: `OrderId(i64)` keys, string and integer enums, and a converted external type work in `find`, filters, `execute_update`, `upsert`, and global query filters on all backends.

### Phase 6 — Docs, examples, release (2 days)

- `docs/data.md`: native types, mapping table, domain types, raw `sqlx` access; a "Migrating from 0.12" section for `from_row(&DbRow)`, `DbPool::inner`, and features.
- Example `crates/data/examples/native_types.rs` (PostgreSQL when `DATABASE_URL_POSTGRES` is set, SQLite otherwise); skill references and `llms.txt`.
- `CHANGELOG.md` 0.13.0 with Added / Changed / Breaking; bump all crates to `0.13.0`.
- Gates: `fmt`, `clippy -D warnings`, workspace tests on all three backends, `cargo doc`, MSRV 1.88, `cargo publish --dry-run --workspace`.

Total: about 16–21 working days.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| Backend differences surface only on PostgreSQL / MySQL | Phase 1 runs the existing suites on all three databases before any driver change. |
| Removing `AnyPool` breaks hand-written entities and raw-pool users | Collect all breaking changes in this release; migration guide with before/after code; `as_<driver>()` for raw access. |
| Three code paths (one per driver) drift apart | One generic implementation over `sqlx::Database` where possible; driver-specific code limited to binders, row decoding, and locks; every test runs on every backend. |
| CI time grows with two database services | Services start in parallel with the build; per-test schemas keep tests parallel; SQLite-only stays the local default. |
| Feature combinations fail to compile (for example `decimal` without `postgres`) | CI checks `--no-default-features` with each backend alone, plus `--all-features`. |
| MySQL / SQLite encodings of `Uuid` and timestamps are ambiguous | Follow `sqlx` defaults, document them in D5, and let converters choose the other encoding. |
| Timestamp precision and time zones differ (MySQL `DATETIME` has no zone) | Store UTC, require `DATETIME(6)` in docs, and test sub-second round trips per backend. |
| MSRV 1.88 vs new dependencies | Pin minimal versions that support 1.88 and verify in the MSRV job with all features. |

## Out of scope

- 0.14.0: `include` / `then_include` with batched split queries, navigations in projections, correlated aggregates over collections, tracking of included entities.
- 0.15.0: model snapshots, schema diffing, generated migrations (`rustnx db migrations add`), SQLite table rebuilds, rename detection.
- Later: static asset manifest and precompression, `TypedResults` and unified OpenAPI routing, auth polish, affected-package build orchestration.

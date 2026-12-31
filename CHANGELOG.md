# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.16.1] - 2026-12-31

CLI improvements: `--affected` works without a `develop` branch, and the agent skill of new workspaces links to the docs of its version. No API is removed.

### Changed

- **Agent skill of new workspaces (`rustnx-cli`)**: the `.agents/skills/rustnx/SKILL.md` written by `rustnx workspace init` now lists framework rules that are easy to miss and links to the docs and examples of the CLI's version. Existing files are not overwritten.
- **Default base of `--affected` (`rustnx-cli`, `rustnx-core`)**: without `--base` and `[affected] base`, the base is now the default branch of the remote (`origin/HEAD`), then `origin/main`, then `origin/develop`. It was always `origin/develop`, an error in repositories without that branch. To keep comparing with `develop` in a repository whose default branch is `main`, set `base = "origin/develop"`. New workspaces are not affected: their `rustnx.toml` sets the base.
- Bumped the workspace and internal crate versions to `0.16.1`. No benchmark: only `rustnx-cli` and `rustnx-core` changed, which the request path does not use.

## [0.16.0] - 2026-12-31

Typed queries for paged read models in `rustnx-data`: `CASE WHEN`, `COUNT(DISTINCT ...)`, comparisons between aggregates, row values for keyset pagination, and PostgreSQL `ILIKE`; plus rollback scoped to one module in a shared migration history. Additive: no breaking changes. Guide: [docs/data.md](docs/data.md).

### Added

- **Case-insensitive search (`rustnx-data`, #59)**: `Column::<E, String>::ilike(pattern)` renders PostgreSQL `ILIKE`. It needs the `postgres` feature; queries on SQLite and MySQL fail with `DataError::UnsupportedBackend`.
- **Row-value comparisons (`rustnx-data`, #59)**: `row((Event::OCCURRED_AT, Event::ID)).lt((at, id))` renders `(occurred_at, id) < (?, ?)` for keyset pagination, with `lt`, `le`, `gt`, and `ge` over two to six columns on every backend.
- **Distinct counts (`rustnx-data`, #61)**: `Column::count_distinct()` renders `COUNT(DISTINCT column)` for `select`, `having`, and ordering, such as the total of a paged list of groups.
- **`CASE WHEN` (`rustnx-data`, #61, #62)**: `case().when(predicate, value).otherwise(value)` works in `select`, `having`, and ordering, and compared with a value in `filter`. `AggregateExpr` gains `eq_expr`, `ne_expr`, `gt_expr`, `ge_expr`, `lt_expr`, and `le_expr` to compare two aggregates.

### Fixed

- **Rollback with a shared migration history (`rustnx-data`, #60)**: `Migrator::rollback_last` ignored `with_allow_missing_applied(true)` and failed when the latest applied migration belonged to another module's migrator. With the option enabled it now rolls back the latest migration registered on the migrator and leaves other records untouched. Without it, an unregistered latest migration is still an error. `docs/data.md` covers modules sharing one database.

### Documentation

- `docs/data.md` shows how to page over a fine-grain table aggregated to its parent (total, grouped page, ordering by an aggregate), a status computed from aggregates, and what still needs raw SQL (#62, #63). The example runs as a test on every backend.
- `docs/data.md` has a keyset pagination guide (#59).

### Changed

- Bumped the workspace and internal crate versions to `0.16.0`. No benchmark was run for this release: only `rustnx-data` changes, which the benchmarked request path does not use.
- Model snapshots and generated migrations, planned for 0.16.0, move to 0.17.0.

## [0.15.2] - 2026-12-30

Fixes and a schema fix for `rustnx-openapi` (#58): responses now use the serialize contract, so an `Option<T>` field of a response is required (possibly `null`) instead of optional in generated clients; types used in both directions that differ are split into `<Name>` (response) and `<Name>Input` (request), with nested types following. Types equal in both directions stay a single component. The public `OpenApiSchemaRegistry` API is unchanged.

### Fixed

- **OpenAPI response schemas used the deserialize contract (`rustnx-openapi`, #58)**: every schema was generated as `schemars` describes deserializing, so an `Option<T>` field of a response was optional (`note?: string | null` in generated clients) although serde always writes it. Responses now use the serialize contract and request bodies and parameters keep the deserialize contract, which also covers `#[serde(default)]`, `skip_serializing_if`, and direction-specific `rename`. A type used in both directions stays one component when both schemas are equal; when they differ, the response keeps `<Name>` and the request side is `<Name>Input` (likewise for types containing it). The public `OpenApiSchemaRegistry` methods keep their signatures and describe request-side schemas.
- **Name collisions of nested types (`rustnx-openapi`, #58)**: two distinct types with the same schema name that only appear as fields were silently numbered (`Owner`, `Owner2`). Generation now logs a `tracing::warn!` for the pattern, and `docs/openapi.md` states that the `SchemaNameConflict` check covers only types used directly on a route (the names `schemars` assigns are not visible, so the check cannot fail closed without rejecting types really named like `Owner2`).

## [0.15.1] - 2026-12-24

Fixes for errors seen by middleware in `rustnx-web` and `rustnx-telemetry`: error responses get their real status in logs and metrics, rejected request bodies pass through the middleware, and trace ids match `X-Trace-Id`. Additive: `RequestContext::is_body_rejected` and `set_trace_identifier` are new; nothing is removed.

### Fixed

- **Errors in logs and metrics (`rustnx-web`, `rustnx-telemetry`, #53)**: a request that ended in an `Err` (an unknown route, a rejected body, or an error a handler returned) was counted as `status="500"` in `http_requests_total`, logged by `use_http_logging` as an `ERROR` without a status, and sent without `X-Trace-Id` / `traceparent`, because the middleware saw the error before it became a response. Both now record the status that is sent (`404` → `warn`, `status="404"`) and add the trace headers, through an `on_starting` hook; the log line keeps the request's span (such as telemetry's `http.request{trace_id=...}`). A scan of random URLs no longer looks like a burst of server errors.
- **Rejected bodies skipped the middleware (`rustnx-web`, #54)**: a `413` (body over the size limit), `408` (body too slow), or `400` (unreadable body) was returned without running any middleware, so it had no CORS headers (a browser reported a CORS failure instead of "too large"), no log line, and no metrics. The middleware now runs for these requests while the endpoint still does not; `RequestContext::is_body_rejected()` tells middleware that the body is missing, and `use_antiforgery` passes such requests on instead of masking the `413` with a `403`.
- **Trace ids did not match (`rustnx-web`, `rustnx-telemetry`, #55)**: with `use_telemetry` and no incoming `traceparent`, the `traceId` in Problem Details and error logs (`RequestContext::trace_identifier`) was a `rustnx-...` counter while `X-Trace-Id` carried the W3C trace id telemetry started, so an error response could not be found in the traces. `use_telemetry` now sets the trace identifier through the new `RequestContext::set_trace_identifier`. Without telemetry, generated ids are `rustnx-<process>-<sequence>` with a random prefix per process, so they no longer repeat after a restart or across replicas (the docs called them unique).

### Changed

- Bumped the workspace and internal crate versions to `0.15.1`. No benchmark: on the benchmarked request path, a successful request only gains one `bool` field in `RequestContext`; the new code runs when a body is rejected or a middleware sees an error, and the benchmark server uses none of the changed middleware (logging, telemetry, CORS, antiforgery).
- The README no longer lists the v0.15.0 roadmap twice.

## [0.15.0] - 2026-12-24

Real-world data and access: upserts on natural keys, `distinct_on`, raw SQL mapped to entities, typed filters in raw SQL, and custom column types for `rustnx-data`; database-backed API keys for `rustnx-auth`; rate limits per plan for `rustnx-web` and `rustnx-auth`; and leaner builds that compile only the chosen driver's SQL dialect. Additive: no breaking changes. Plan: [v0.15.0 roadmap](docs/roadmap-v0.15.0.md); guides: [docs/data.md](docs/data.md), [docs/auth.md](docs/auth.md), [docs/rate-limiting.md](docs/rate-limiting.md), [Choosing Features](docs/quick-start.md#choosing-features).

### Security

- `docs/auth-security.md` covers database-backed API keys and per-plan rate limits (threats, defenses, regression tests, residual risks such as the per-process key cache). `SECURITY.md` lists every crate in scope, the supported version, the new defaults, and the middleware order for per-plan limits.
- A full API key cache now drops expired entries, then unknown ids, before known keys, so a flood of guessed keys cannot evict real ones. New regression tests: store errors fail closed and are not cached; tier names cannot inject `RateLimit` header parameters.

### Added

- **A README for every crate**: crates.io and docs.rs now show what each crate does, how to install it, a minimal example, and links to the guides in `docs/`. The READMEs are the crate-level docs (`#![doc = include_str!("../README.md")]`), so their examples compile as doctests.
- **Leaner builds (`rustnx-data`)**: sea-query's SQL dialects follow the driver features (`sqlite` → `backend-sqlite`, ...), so a PostgreSQL-only build no longer compiles the SQLite and MySQL query builders. Rendering SQL for a backend whose feature is off panics with the feature to enable. `docs/quick-start.md` → Choosing Features lists what each `rustnx` feature brings in. Every single-driver build (`--no-default-features --features sqlite|postgres|mysql`) now passes clippy and its tests: driver-specific tests and SQLite-only helpers are gated, and the `native_types` example declares its required features.
- **Database-backed API keys (`rustnx-auth`)**: `ApiKeyStore` (`find(id)` → `StoredApiKey { hash, principal, expires_at }`) with `ApiKeyOptions::with_store::<S>()`, resolved from the request's DI scope; keys `<tag>_<id>_<secret>` (`with_key_tag`) generated by `ApiKey::generate`, stored as SHA-256 and compared in constant time; lookups (unknown ids included) cached for `with_cache_ttl` (default 60 s) in the `ApiKeyCache` singleton, with `invalidate(id)` for revocation. `with_service_validator(|key, services| ...)` gives validators the request's services.
- **Custom column types (`rustnx-data`)**: `CustomColumnType` (`store_type(backend)`, `encode`, `decode`, optional `parameter_cast(backend)` and `null_value`) makes a type RustNX does not know, such as a PostGIS `geometry`, a full entity field; it implements `DbValue` and `ColumnInput`. Its store type is recorded as `ColumnType::Custom(CustomStoreType)`, and `DbContext::check_model_backend` (run by `#[derive(DbContext)]`) fails with `UnsupportedBackend` on a backend without one. `DbRow::raw_bytes(column)` reads columns of types sqlx does not know. Filter values of such types are cast per backend (`location = CAST($1 AS geometry)`). `rustnx_data::Value` re-exports `sea_query::Value` for `encode`. Missing column types now report "`T` is not a column type" with the ways to add one. CI runs PostgreSQL tests on the `postgis/postgis:16-3.4` image.
- **Rate limits per plan (`rustnx-web`, `rustnx-auth`)**: `RateLimitPolicy::per_tier(|ctx| ...)` returns a `TieredRateLimitPolicy` with `.limit(tier, limiter)`, a required `.fallback(limiter)`, and `.partition_by(|ctx| ...)`; each tier has its own limiter, and unknown tiers are logged once. `rustnx-auth`'s `ClaimRateLimitExt` adds `RateLimitPolicy::per_claim("plan")`, partitioned per user (`sub`). Tiered responses carry `RateLimit-Policy` and `RateLimit` headers naming the tier. Also `TokenBucketLimiter::per_minute` / `per_second`, `RateLimiter::quota` (default `None`), `RateLimitQuota`, and `RateLimitLease::with_remaining` / `remaining`; `add_policy` and `set_default_policy` accept `impl Into<RateLimitPolicy>`.
- **`upsert_on` (`rustnx-data`)**: upserts with a natural key (a unique index) as the conflict target, `update(columns)` to choose what is overwritten, and `UpsertOutcome { inserted, updated }` from `execute` / `execute_many`. The target is checked against the model's primary key and unique indexes. Counts come from `RETURNING (xmax = 0)` on PostgreSQL, and from a key lookup in the same transaction on SQLite and MySQL.
- **`distinct_on` (`rustnx-data`)**: `SELECT DISTINCT ON` for "first row per key" queries on PostgreSQL, with the distinct columns put in front of the `ORDER BY`.
- **Raw SQL (`rustnx-data`)**: `DbContext::sql_query::<E>(sql)` maps rows to entities with the model's mapping, `sql_query_as::<T>` maps them to tuples and `#[derive(FromRow)]` types, and `sql_execute(sql)` runs a statement. All three have `bind` / `bind_value` / `bind_all` and run inside the active transaction. `DbSet::filter_sql(filter, first_param)` renders a typed filter to a `SqlFragment { sql, params }` for raw SQL.
- `DbContext::postgres()`, `mysql()`, and `sqlite()` return the sqlx pool or `DataError::UnsupportedBackend`.
- `DataError::UnsupportedBackend { backend, feature }` for features a backend lacks (`distinct_on` on SQLite and MySQL, a pool accessor for another driver), and `CommandKind::Sql` for `sql_execute`.

### Changed

- Bumped the workspace and internal crate versions to `0.15.0`. No benchmark: since 0.14.1, the benchmarked request path (server, routing, `RequestContext`, middleware pipeline, `rustnx-hosting`, `rustnx-http`) is unchanged; `rustnx-web` changes only in the rate limiter, which the benchmark does not use. Tiered limits were measured separately: about 1 µs over a single policy per request.

## [0.14.1] - 2026-12-23

Workspace tooling for `rustnx-cli` and `rustnx-core`: affected-package builds, crate boundary checks, and `target/` size tools. Additive; the framework crates are unchanged apart from the version. Plan: [v0.14.1 roadmap](docs/roadmap-v0.14.1.md); guide: [docs/cli.md](docs/cli.md).

### Added

- **Affected packages (`rustnx-cli`, `rustnx-core`)**: `rustnx affected [--base REF] [--json]` lists the packages changed since a git base (committed, staged, unstaged, and untracked files) and their transitive dependents, including dev-dependents, each with its reason. `build`, `check`, and `test` take `--affected` / `--base` and run Cargo with one `-p` per affected package. Root `Cargo.toml`, `Cargo.lock`, `rustnx.toml`, toolchain files, Cargo config, and `[affected] global` globs affect every package. Library API: `Workspace::affected`, `AffectedOptions`, `Affected`, `AffectedError`.
- **Crate boundaries (`rustnx-cli`, `rustnx-core`)**: `[boundaries]` rules in `rustnx.toml` (allowed workspace dependencies per package directory glob, `deny-external` for direct external crates, `[boundaries.options] check-dev`) are enforced by `rustnx boundaries [--json]` (exit 1 on violations) and warned about by `rustnx ref add`. `rustnx_core::boundaries::check_workspace(path)` runs the same check in a `#[test]`. Configuration typos are errors. Library API: `Workspace::check_boundaries`, `BoundaryViolation`, `BoundaryError`.
- **`rustnx target` (`rustnx-cli`)**: `size` (per profile, category, and package; btrfs compression note; `--json`), `gc` (removes artifacts of packages and versions missing from `Cargo.lock`, of another `rustc`, and old incremental sessions; `--older-than`, `--dry-run`, `--json`; holds Cargo's build lock and stops on unrecognised layouts; Unix only), and `tune` (writes a dev profile without dependency debuginfo to the root `Cargo.toml` after confirmation, keeping existing values).
- `rustnx_core::manifest::apply_lean_dev_profile`; standalone `rustnx new` and `rustnx workspace init` write `[profile.dev] debug = "line-tables-only"` and `[profile.dev.package."*"] debug = false`.

### Changed

- The `rustnx.toml` template sets `[affected] base` and documents both boundary rule forms; the generated `AGENTS.md` and skill mention `boundaries`, `--affected`, and `target gc`.
- This repository's dev profile drops debuginfo for dependencies (`target/` 7.2 GB → 4.1 GB for a test-and-clippy cycle).
- Bumped the workspace and internal crate versions to `0.14.1`. No benchmark: the changes since 0.14.0 are confined to `rustnx-cli`, `rustnx-core`, the build profile, and docs, and leave the benchmarked request path untouched.

## [0.14.0] - 2026-12-23

Relations in queries for `rustnx-data`: relation configuration from either side, `include` / `include_with` with split queries, and navigation expressions; plus `insert_ignore` and row locks. Plan: [v0.14.0 roadmap](docs/roadmap-v0.14.0.md); guide: [docs/data.md](docs/data.md#relations). Tour: `cargo run -p rustnx-data --example relations`.

### Added

- **Relation configuration (`rustnx-data`, `rustnx-data-macros`)**: `EntityTypeBuilder::has_many` (`with_one`, `has_foreign_key` on the target, `has_principal_key`), `RelationBuilder::with_one` (one-to-one) and `has_principal_key` (alternate keys), and `Option<Box<T>>` reference navigations for self-references. Relations are resolved when the model is built; a missing foreign key, an unknown column, or joined columns of different type kinds fail the build with the relation named.
- **`include` / `include_with` (`rustnx-data`)**: EF Core `Include` with split queries (one `IN (...)` query per navigation and 1,000 keys) for references and collections on `to_list` and `first_or_default`. `include_with(nav, |q| ...)` filters, orders, and nests includes (`ThenInclude`). Included entities follow the root query's tracking and the target's global query filters. `Navigation::with_setter` makes hand-written navigations loadable; `#[derive(Entity)]` generates the setters.
- **Navigation expressions (`rustnx-data`)**: `Order::CUSTOMER.then(Customer::NAME)` (`NavigationValue`), and on collections `count`, `count_where`, `sum`, `avg`, `min`, `max`, `any`, `any_where`, and `all`, usable in `filter`, `select`, `having`, and ordering. They render as correlated subqueries that include the target's global query filters; queries without navigations render unchanged.
- **Query additions (`rustnx-data`)**: `Column::is_in` / `not_in`, `ColumnExpr::not()` and `!predicate` (`std::ops::Not`), and `order_by` / `then_by` keys that are aggregates or navigation values (`OrderKey`).
- **`insert_ignore` / `insert_ignore_many` (`rustnx-data`)**: insert rows and skip those that collide with an existing key or unique index (`ON CONFLICT DO NOTHING`; MySQL `INSERT IGNORE`), returning the number inserted.
- **Row locks (`rustnx-data`)**: `DbQuery::for_update`, `for_share`, `skip_locked`, and `no_wait` on PostgreSQL and MySQL; SQLite and locks combined with `include` fail with `DataError::InvalidEntity`.
- Constructors for metadata types: `ColumnMetadata::with_*`, `KeyMetadata::new`, `IndexMetadata::new`, `RelationMetadata::new`, `EntityMetadata::new` / `with_relations`.

### Changed

- `SUM` on integer columns is cast back to the column's type on PostgreSQL and MySQL, and `AVG` to a double, so aggregate projections decode on every backend (previously SQLite only).
- CI runs `cargo-semver-checks` against the last release (informational on pull requests).
- Bumped the workspace and internal crate versions to `0.14.0`. No benchmark: the changes since 0.13.0 are confined to `rustnx-data` / `rustnx-data-macros`, docs, and CI, and leave the benchmarked request path (server, routing, middleware, hosting, `rustnx-http`) untouched.

### Breaking

- **`#[non_exhaustive]` (`rustnx-data`)**: `ColumnMetadata`, `EntityMetadata`, `KeyMetadata`, `IndexMetadata`, `RelationMetadata`, `PropertyConfig`, `PendingChange`, `DataError`, `CommandKind`, `RelationKind`, `DeleteBehavior`, `ColumnType`, and `DbBackend`. Build metadata with the new constructors, and add `_ =>` arms to matches. Future additions to these types are no longer breaking. See [Migrating from 0.13](docs/data.md#migrating-from-013).
- **`order_by` / `order_by_desc` / `then_by` / `then_by_desc` take `impl OrderKey<E>`** instead of `Column<E, T>`; column arguments compile unchanged.
- `ColumnExpr::into_simple_expr` and `AggregateExpr::into_simple_expr` panic for navigation expressions, which resolve only inside a query.

## [0.13.0] - 2026-12-20

Driver-dispatched pools and rows, native database types, `DbValue` / `ValueConverter` domain types, and multi-database CI for `rustnx-data`. Plan: [v0.13.0 roadmap](docs/roadmap-v0.13.0.md); guide: [docs/data.md](docs/data.md). Tour: `cargo run -p rustnx-data --all-features --example native_types`.

### Added

- **Driver-specific pools and rows (`rustnx-data`)**: `DbPool` now dispatches directly to `sqlx::SqlitePool`, `PgPool`, and `MySqlPool` with per-driver parameter binding (`BindNative`) and `DbRow` decoding (fixing 0.12's SQLite `bool` decoding gap). Added `DbPool::as_sqlite()`, `as_postgres()`, `as_mysql()`, and `close()`, plus `DbRow::try_get`, `get`, `get_at`, `is_null`, `as_sqlite()`, `as_postgres()`, and `as_mysql()`.
- **`DbValue` contract & `ColumnType` metadata (`rustnx-data`, `rustnx-data-macros`)**: `DbValue`, `ColumnRef`, `ColumnInput`, and `ColumnType` (recorded on `ColumnMetadata::column_type` with configured `max_length`, `precision`, and `scale` facets). `#[derive(Entity)]` delegates `to_values`, `from_row`, `key_value`, and `ColumnMetadata::column_type` to `DbValue`.
- **Native database types behind features (`rustnx-data`, `rustnx`)**: added optional `uuid` (`Uuid`), `chrono` (`DateTime<Utc>`, `NaiveDateTime`, `NaiveDate`, `NaiveTime`), `time` (`OffsetDateTime`, `PrimitiveDateTime`, `Date`, `Time`), `decimal` (`Decimal`, including `Numeric` for `SUM`/`AVG`), and `json` (`serde_json::Value`, `Json<T>`) features, also exposed on `rustnx` as `data-uuid`, `data-chrono`, `data-time`, `data-decimal`, and `data-json`.
- **Domain types (`rustnx-data`, `rustnx-data-macros`)**: `#[derive(DbValue)]` for single-field newtype structs and unit enums (`#[db_value(rename_all = "...")]`, `#[db_value(rename = "...")]`, and `#[db_value(repr = i16 | i32 | i64)]`), plus `ValueConverter` / `Converted<C>` and `#[column(converter = ...)]` for external types. `ModelBuilder` validates that `max_length` and `precision`/`scale` facets match the provider's store type.
- **Multi-database CI & test harness**: CI `check` job runs the data suites against SQLite, PostgreSQL 16, and MySQL 8 via `RUSTNX_TEST_DATABASES`; local `cargo test` defaults to in-memory SQLite with no external server required.

### Changed

- Bumped the workspace and internal crate versions to `0.13.0`.
- Fixed key-only entity `upsert` on MySQL (`sea-query`'s `do_nothing()` generated invalid `ON DUPLICATE KEY IGNORE`; now emits a no-op `ON DUPLICATE KEY UPDATE` on the key column).

### Breaking

- **Removed `sqlx/any` (`rustnx-data`)**: `DbPool::inner() -> &AnyPool` is removed; use `DbPool::as_sqlite()`, `as_postgres()`, or `as_mysql()`. Hand-written `Entity::from_row` implementations must take `&DbRow` instead of `&sqlx::any::AnyRow`.
- **`Column<E, T>` requires `T: DbValue` (`rustnx-data`)**: custom column types must derive `DbValue` or use `#[column(converter = ...)]`.

## [0.12.1] - 2026-12-20

### Added

- **`http` re-exports (`rustnx-web`, `rustnx-http`, `rustnx`)**: the `http` types RustNX's API already uses are re-exported, so applications no longer need their own `http` dependency (which also rules out mismatched `http` versions). `rustnx::web` re-exports the crate as `rustnx::web::http` plus `StatusCode`, `Method`, `HeaderMap`, `HeaderName`, `HeaderValue`, `Uri`, and the `header` constants; `rustnx::http` (the client) re-exports the same types plus `Request` and `Response`; `rustnx::prelude` includes `StatusCode`. Docs and skill examples now use `rustnx::web::StatusCode` and drop `http = "1"`.

### Changed

- Bumped the workspace and internal crate versions to `0.12.1`. Additive release; no benchmark (the request path is unchanged).

## [0.12.0] - 2026-12-20

EF Core-style data model and typed queries for `rustnx-data`. Design: [ADR 0002](docs/decisions/0002-ef-core-style-data-model-and-typed-queries.md); plan: [v0.12.0 roadmap](docs/roadmap-v0.12.0.md); guide: [docs/data.md](docs/data.md). Tour: `cargo run -p rustnx-data --example typed_queries`.

### Added

- **Entity derive and model metadata (`rustnx-data`, new `rustnx-data-macros`)**: `#[derive(Entity)]` with `#[entity(table)]`, `#[key]` (composite keys as tuples), `#[column(name, max_length, precision, scale, skip)]`, `#[concurrency_token]`, and `#[navigation]`, generating typed column constants (`Order::TOTAL`) and `EntityMetadata`. `Option<T>` fields are nullable. `EntityTypeConfiguration` / `EntityTypeBuilder` (EF `IEntityTypeConfiguration<T>`): `property(..).has_max_length / has_precision / has_scale`, `has_index`, `has_unique_index`, `has_key`, and relations with `has_one(..).with_many(..).has_foreign_key(..).on_delete(..)`. `ModelBuilder` / `ModelMetadata` validate duplicate tables and columns, unmapped key and index columns, and missing or unknown foreign keys. The derives work through the `rustnx` facade and with a renamed `rustnx-data` dependency.
- **Application contexts (`rustnx-data`)**: `#[derive(DbContext)]` on a struct with `DbSet<E>` fields, `OnModelCreating` (`has_default_schema`, `add_entity`, `add_configured`, `has_query_filter`), and the `DbContextBase` trait; the model is built once per context type and cached. `add_db_context::<T>` / `add_db_context_from_configuration::<T>` register a singleton `ContextPool<T>` and a scoped `T` with `DbContextOptions<T>` per context type, so an application can use several databases.
- **Typed queries (`rustnx-data`)**: `filter` with typed column expressions (`eq`, `ne`, `gt`, `ge`, `lt`, `le`, `is_null`, `is_not_null`, `like`, `starts_with`, `ends_with`, `and`, `or`; entity and value types checked at compile time), `order_by` / `order_by_desc` / `then_by` / `then_by_desc`, `group_by` / `having`, `select` into tuples (up to 12) or `#[derive(FromRow)]` DTOs (`DbSelectQuery`), aggregates (`count::<E>()`, `sum`, `avg`, `min`, `max`, `count`), `stream()` that reads rows as they arrive (EF `AsAsyncEnumerable`), `any()`, and `to_query_string()`.
- **Writes (`rustnx-data`)**: `DbSet::upsert` / `upsert_many` (`INSERT ... ON CONFLICT DO UPDATE`, or `ON DUPLICATE KEY UPDATE` on MySQL), and set-based `DbQuery::execute_update(|s| s.set(col, value))` / `execute_delete()` (EF `ExecuteUpdate` / `ExecuteDelete`), which run inside the active transaction and reject `skip`, `take`, `group_by`, and `having`.
- **Dirty tracking and concurrency tokens (`rustnx-data`)**: tracked entities keep their loaded values; `UPDATE` writes only the changed columns (including `NULL` transitions) and sends nothing when nothing changed. `#[concurrency_token]` columns are compared with the loaded value (or the value a detached entity carries) on `UPDATE` and `DELETE`, and a stale row fails the save with `DataError::ConcurrencyConflict`.
- **`SaveChangesInterceptor` (`rustnx-data`)**: `before_save`, `after_save`, `before_command`, and `after_command` hooks around `save_changes` and every write command (including `upsert`, `execute_update`, and `execute_delete`), added with `DbContextOptions::add_interceptor` or `DbContext::with_interceptor` and run in order. `SaveChangesEvent::for_each_entry` edits pending entities before they are saved (`set`, typed `set_column`, and `set_state` for soft deletes), for audit columns and soft deletes. An error before or during the commands rolls the save back.
- **Global query filters (`rustnx-data`)**: `ModelBuilder::has_query_filter::<E>` (EF `HasQueryFilter`) applies to every query, `find`, `count`, `stream`, projections, `execute_update`, and `execute_delete`; `ignore_query_filters()` skips them. Filters read per-request values set with `DbContext::set_filter_value` through `FilterContext`; `require::<T>()` fails the query when the value is missing instead of returning every tenant's rows.

### Changed

- Bumped the workspace and internal crate versions to `0.12.0`; the new `rustnx-data-macros` crate is published with them. No paired benchmark this release: the request path benchmarked against `0.10.0` is unchanged; the changes are in `rustnx-data`.
- **`rustnx-data`**: tracked `update` now writes only changed columns, and an entity marked modified without changes sends no `UPDATE` (so it no longer fails with `ConcurrencyConflict` when the row is gone). Triggers on unchanged columns no longer fire. `remove` of an entity that is not tracked now checks its concurrency tokens.
- **Breaking (`rustnx-data`)**: `add_db_context` and `add_db_context_from_configuration` take the context type, like ASP.NET Core's `AddDbContext<TContext>`: `add_db_context::<AppDbContext>(...)` for a `#[derive(DbContext)]` context, `add_db_context::<DbContext>(...)` for the plain context (configured by `DbContextOptions<DbContext>`), or `add_db_context::<()>(...)` to keep using the untyped `DbContextOptions`. Calls without a type no longer compile (the type cannot be inferred from the closure).

  ```rust
  // before
  services.add_db_context(|o| o.connection_string = url.clone());
  // after
  services.add_db_context::<DbContext>(|o| o.connection_string = url.clone());
  ```
- **Breaking (`rustnx-data`)**: `DbSet` and `DbQuery` no longer have a lifetime parameter (`DbSet<'a, E>` → `DbSet<E>`); they own a handle to their context and are `Clone`. `DbContext` is now a cheap `Clone` handle whose clones share the pool, change tracker, and transaction.
- **Breaking (`rustnx-data`)**: `DbQuery::order_by` takes a typed column (`order_by(Order::TOTAL)`, `order_by_desc`, `then_by`, `then_by_desc`) instead of a column name and `Order`; `try_order_by(name, order)` keeps the string form. Hand-written entities can use `Column::<E, T>::new("name")`.
- **Breaking (`rustnx-data`)**: `DbQuery::to_query_string` returns `Result<String>`, since global query filters can fail (for example a missing filter value).
- **Breaking (`rustnx-data`)**: `#[derive(DbContext)]` adds inherent `new`, `core`, `pool`, `set`, and `model` methods to the context struct, so it cannot also define methods with those names.

## [0.11.0] - 2026-12-19

### Added

- **Authentication security model (docs)**: [docs/auth-security.md](docs/auth-security.md) maps each threat handled by cookies, CSRF, JWT Bearer and key rotation, OpenID Connect, OAuth, and return-URL handling to its defense and regression test, and lists residual risks. New regression tests: Data Protection key rotation keeps cookie sessions while revocation ends exactly the sessions a key protected, and abandoned JWKS refreshes.
- **OAuth and social sign-in (`rustnx-auth`)**: `add_oauth(|o| ...)` (ASP.NET Core `AddOAuth`) and the presets `add_google`, `add_microsoft_account` (with `with_microsoft_tenant`), and `add_github`. Authorization code flow with PKCE `S256`, protected `state`, single-use correlation cookies, local-only return URLs, the same client authentication methods as OpenID Connect, token errors reported even when sent with `200` (GitHub), the user endpoint mapped to claims with `ClaimActions` (`map_json_key`, `map_json_sub_key`, `map_custom_json`, `map_all`, `delete_claim`), GitHub's primary verified email from `/user/emails`, `save_tokens`, `access_denied_path`, and `OAuthEvents` (`on_redirect_to_authorization_endpoint`, `on_creating_ticket` with the provider's HTTP client, `on_remote_failure`). `RemoteRedirectContext` and `RemoteFailureContext` are shared with OpenID Connect (`OpenIdConnectRedirectContext` is now an alias).
- **OpenID Connect sign-in (`rustnx-auth`)**: `add_openid_connect(|o| ...)` (ASP.NET Core `AddOpenIdConnect`): authorization code flow with PKCE `S256`, discovery and rotating JWKS (shared with JWT Bearer), `nonce`, `state` protected with Data Protection, single-use correlation cookies (`SameSite=Lax`, or `None; Secure` for `OpenIdConnectResponseMode::FormPost`), ID token validation (signature from the JWKS, or the client secret for `HS*` ID tokens of confidential clients; issuer, audience, `azp`, lifetime, nonce), client authentication with `client_secret_post`, `client_secret_basic`, `client_secret_jwt`, or `private_key_jwt` (`ClientAuthenticationMethod`, `ClientAssertionKey`; chosen from the options and discovery by default), optional userinfo claims, sign-in through a local scheme, `save_tokens` (`id_token`, `access_token`, `refresh_token`, `token_type`, `expires_at`), `access_denied_path`, federated sign-out to `end_session_endpoint` with `id_token_hint` and `/signout-callback-oidc`, local-only return URLs, and `OpenIdConnectEvents` (`on_redirect_to_identity_provider`, `on_redirect_to_identity_provider_for_sign_out`, `on_token_validated`, `on_remote_failure`). Invalid options or a missing `DataProtectionProvider` fail the build.
- **JWT Bearer with rotating JWKS (`rustnx-auth`)**: `with_authority` / `with_metadata_address` (OpenID Connect discovery through `rustnx-http`), `with_jwks_uri`, and `with_jwk_set` on `JwtBearerOptions`. `ConfigurationManager` caches keys by `kid`, refreshes every `automatic_refresh_interval` (12 h) or the key set's `Cache-Control: max-age` with jitter, revalidates with `ETag` / `304`, refreshes once (single-flight, at most every `refresh_interval`) for an unknown `kid`, and keeps the last known good keys when the issuer is down. Key sets accept only asymmetric algorithms (`valid_algorithms`), ignore `oct` and encryption keys, and require an audience. `JwtBearerEvents` (`on_message_received`, `on_token_validated`, `on_authentication_failed`, `on_challenge`), `JwtBearerError`, RFC 6750 challenges (`WWW-Authenticate: Bearer error="invalid_token", error_description="..."`, `include_error_details`), `save_token`, `AuthenticationProperties::store_tokens` / `get_token` / `get_tokens` / `update_token_value`, and `ctx.get_token(name)` / `get_token_with_scheme`. Metadata is fetched with the options' `with_http_client`, the `HttpClient` in DI, or a default client; `https` is required unless `with_require_https_metadata(false)`. New default `tls` feature on `rustnx-auth`.
- **CSRF with cookie authentication (`rustnx-web`, `rustnx-auth`)**: `AntiforgeryOptions::with_data_protection()` (`AntiforgeryTokenFormat::DataProtection`) protects the cookie and request tokens with the Data Protection key ring instead of an HMAC secret; request tokens are also read from `multipart/form-data` fields; `Antiforgery::issued_tokens`. `AntiforgeryAuthExt::bind_to_authenticated_user()` binds tokens to `antiforgery_user_binding(user)` (authentication type + `sub` / `nameidentifier` / `upn`), so they survive sliding renewals but not a change of user, and a successful `sign_in` / `sign_out` rotates the antiforgery cookie and token (`set_rotate_antiforgery(false)` to opt out).
- **Cookie authentication (`rustnx-auth`)**: `add_cookie_authentication(|o| ...)` (ASP.NET Core `AddCookie`) stores the ticket in a cookie encrypted and authenticated with Data Protection under a scheme-bound purpose; tampered, foreign and expired cookies authenticate as anonymous. Defaults to `HttpOnly`, `Secure`, `SameSite=Lax`, a 14-day lifetime with sliding renewal (`allow_refresh` and `with_sliding_expiration` opt out), session cookies unless the ticket is persistent, and `login_path` / `access_denied_path` redirects with `ReturnUrl`. `__Host-` / `__Secure-` / `SameSite=None` rules, local redirect paths and a registered `DataProtectionProvider` are checked at build; large tickets are split into chunk cookies (`chunk_size`, default 4050; missing or bogus chunks read as no cookie, leftovers are expired); `sign_in` / `sign_out` only redirect to local URLs (`is_local_url`), reading `ReturnUrl` on `login_path` / `logout_path`; AJAX requests get `401` / `403` with `Location`; `CookieAuthenticationEvents` provides `on_validate_principal` (reject deletes the cookie, replace + `should_renew` persists), `on_signing_in`, `on_redirect_to_login` and `on_redirect_to_access_denied`. `AuthenticationContextExt` adds `ctx.sign_in` / `sign_out` / `challenge` / `forbid` / `authenticate_with_scheme`, whose cookies are added to whatever response the endpoint returns, and `AuthenticationBuilder::add_scheme_factory` builds custom schemes from DI.
- **Authentication lifecycle core (`rustnx-auth`)**: `AuthenticationTicket` and `AuthenticationProperties` (`redirect_uri`, `issued_utc`, `expires_utc`, `is_persistent`, `allow_refresh`, serialized `items`, in-process `parameters`); `AuthenticationService::challenge` / `forbid` / `sign_in` / `sign_out` with `*_with_scheme` variants and per-operation defaults that fall back like ASP.NET Core (forbid → challenge, sign-out → sign-in, then the default scheme), validated at build; `AuthorizationPolicyBuilder::add_authentication_schemes` to authenticate, challenge and forbid a policy through specific schemes (principals merged); browser schemes redirect to `login_path()` / `access_denied_path()` with an escaped `ReturnUrl`; `AuthenticationHandler::handles_requests` / `handle_request` let remote schemes answer their callback before authentication; `sign_in` requires an authenticated principal (`set_require_authenticated_sign_in`); each scheme authenticates at most once per request (the middleware, policies and `authenticate_with_scheme` share a per-request cache that `sign_in` / `sign_out` clear).
- **Static asset and file caching (`rustnx-web`)**: `map_assets`, `map_fallback_to_file`, and `map_static` now send validators and answer conditional `GET`/`HEAD` requests with `304 Not Modified` (`If-None-Match` / `If-Modified-Since`, weak ETag comparison, `If-None-Match` precedence). `Asset` derives a strong SHA-256 ETag, defaults to `Cache-Control: no-cache`, accepts precomputed `.with_sha256` / `.with_last_modified`, and exposes `fingerprint()` / `fingerprinted_path(...)`; matching fingerprinted paths are served with `Cache-Control: public, max-age=31536000, immutable` unless the asset sets its own policy (stale fingerprints return 404). The `rust-embed` adapter uses build-time SHA-256 and modification metadata, `include_dir` borrows static bytes and caches digests per path, and `map_static` streams files with a weak size/mtime ETag plus `Last-Modified`.
- **Data Protection (`rustnx-web`)**: `DataProtectionProvider` / `DataProtector` for authenticated encryption of payloads that round-trip through untrusted clients, with AES-256-GCM and ChaCha20-Poly1305, HKDF-derived per-payload subkeys, purpose-chain and application isolation, automatic key rotation with a configurable lead, key revocation, and `add_data_protection` DI registration. Keys persist through `InMemoryKeyStore` or `FileSystemKeyStore` (atomic writes, `0600` permissions, directory fsync), with unknown key ids triggering a store reload.

### Changed

- Bumped the workspace and internal crate versions to `0.11.0`. No paired benchmark this release: the request path benchmarked against `0.10.0` (server, routing, `RequestContext`, middleware pipeline, `rustnx-hosting`, `rustnx-http`) is unchanged; the changes are opt-in (`rustnx-auth`, Data Protection, antiforgery) or limited to static file and asset responses.
- **Breaking (`rustnx-auth`)**: `add_jwt_bearer` and `add_api_key` take a closure that configures the options, like `add_cookie_authentication`, `add_openid_connect`, and ASP.NET Core's `AddJwtBearer(options => ...)`. `JwtBearerOptions` and `ApiKeyOptions` implement `Default`, and their builders take `&mut self`. The JWT key source is chosen with `with_authority` / `with_metadata_address` / `with_jwks_uri` / `with_jwk_set` / `with_signing_key` / `with_hs256_secret` instead of the constructors (`from_authority`, `from_metadata_address`, `from_jwks_uri`, `from_jwk_set`, `new`, `with_hs256_secret`, `try_with_hs256_secret`, and `with_algorithm` are removed); options without a key source, or with an HS256 secret under 32 bytes, fail at `build()` instead of panicking. `ApiKeyOptions::new(validator)` becomes `with_validator(validator)`; a missing validator or an invalid header name fails the build, and `ApiKeyHandler::new` returns a `Result`. New `with_scheme_name` on both.

  ```rust
  // before
  .add_jwt_bearer(JwtBearerOptions::from_authority(url).with_audience("api"))
  .add_api_key(ApiKeyOptions::new(validate).with_header("X-Key"))
  // after
  .add_jwt_bearer(|o| { o.with_authority(url).with_audience("api"); })
  .add_api_key(|o| { o.with_validator(validate).with_header("X-Key"); })
  ```
- **Breaking (`rustnx-auth`, JWT Bearer)**: `JwtBearerOptions::decoding_key` and `algorithm` are no longer public fields (use `with_signing_key` or the key set methods), and `JwtBearerHandler::new` returns a `Result` (`add_jwt_bearer` reports invalid options at `build()`). When `issuer` or `audience` is configured, tokens without `iss` / `aud` are now rejected instead of accepted. The challenge always uses the `Bearer` auth-scheme (not the scheme name) with RFC 6750 error parameters, and only `Bearer` credentials are read even when the scheme is renamed. String arrays in non-role claims (such as `aud` or `amr`) now become one claim per value.
- **Breaking (`rustnx-auth`)**: `use_authentication()` now runs only the default authenticate scheme instead of every registered scheme in turn. Apps that relied on a second scheme (for example API keys next to JWT) should list both on the policy with `.add_authentication_schemes([...])`. `AuthenticationResult::Success` now holds an `AuthenticationTicket` (use `AuthenticationResult::success_for(principal, scheme)`), and `Fail` is `Fail { message, properties }` (use `AuthenticationResult::fail(message)`). `403` responses no longer include `WWW-Authenticate`. Default `sign_in` / `sign_out` on `AuthenticationHandler` now return an error instead of `200 OK`.

### Fixed

- **JWT Bearer key refresh (`rustnx-auth`)**: a refresh for an unknown `kid` that was abandoned mid-fetch (the client disconnected while the issuer was slow) no longer uses up the `refresh_interval` rate limit, which kept a newly rotated-in key from loading for up to 5 minutes.
- **Antiforgery (`rustnx-web`)**: issuing tokens more than once in a request (for example rotating, then reading them again) now writes a single antiforgery cookie that matches the returned request token; previously each call appended its own `Set-Cookie`.

## [0.10.0] - 2026-12-11

### Added

- **Built-in HTTP/1 client (`rustnx-http`)**: `HttpClient` (hyper + rustls, TLS on by default) with buffered requests/responses, `get`/`post`/`send`/`send_keyed`, default headers, per-request timeout, automatic W3C `traceparent` injection (child span per attempt under `use_telemetry`, shared trace across retries), an `http.client` tracing span, `ResiliencePipeline` integration (retry/circuit breaker/per-key rate limiter), a pluggable `Transport` trait, and `add_http_client` DI registration. Exposed as `rustnx::http` behind the `http` feature. MVP scope: HTTP/1.1, buffered bodies, no redirects/proxy/tracestate. Bounded by default: a 100 s per-attempt timeout, a 10 s connect timeout and a 10 MiB response body limit (`HttpClientError::ResponseTooLarge`). With a pipeline, `408`/`429`/`5xx` responses are retried and counted by the circuit breaker, and the last response is returned when attempts run out. The span's `url` omits userinfo and the query string. `Retry-After` (seconds or HTTP-date) delays the next attempt, up to `max_retry_after` (60 s); a longer request returns the response without retrying. TLS uses the `aws-lc-rs` provider explicitly (post-quantum `X25519MLKEM768` preferred, needs a C compiler to build), so it does not panic when another dependency enables `ring`. `propagate_trace_context(false)` stops sending `traceparent` (for third-party APIs), multi-valued default headers keep every value, and `HttpClientOptions::transport` sets a custom transport through `add_http_client`.

- **Trace context API (`rustnx-telemetry`)**: `current_trace_context()` returns the active request's W3C `TraceContext`, `with_trace_context(context, future)` runs work under a given context, and `TraceContext::root()` / `child()` start or continue a trace, so outbound calls and background work can join the request's trace.

- **Per-route body size limit (`rustnx-web`)**: `.with_max_body_size_bytes(bytes)` on a route or route group overrides the server-wide request body limit for those endpoints.

- **Outbound rate limiting (`rustnx-resilience`)**: `TokenBucketRateLimiter` paces calls per key with an async token bucket (`acquire`, `acquire_with_token`, non-blocking `try_acquire`) and bounded bucket eviction (`max_entries`, default 10 000). Compose it into a `ResiliencePipeline` with `.with_rate_limiter(TokenBucketRateLimiterOptions::new(...))` and choose the bucket with `.execute_keyed(key, ...)` or `.execute_with_token_and_key(token, key, ...)`.

- **Experimental per-core serving (`rustnx-web`)**: `HttpServerOptions::per_core_workers` (default `None`) serves connections on N dedicated threads, each with its own single-threaded runtime and `SO_REUSEPORT` listener; a connection never moves between threads. Unix only. Under uniform load with many connections it lowers p99 latency markedly (c=1024: `2.3–4.2x` lower); with CPU spikes inside handlers, a few heavy connections, or few upstream connections (e.g. behind a reverse proxy) the default work-stealing runtime is more predictable. While the server runs, other processes of the same user can bind the same port.

- **SQLite pragmas (`rustnx-data`)**: `DbContextOptions::sqlite` (`SqliteOptions`) sets `PRAGMA journal_mode`, `synchronous` and `busy_timeout` on every new pool connection, from code or configuration (`sqlite.journal_mode = "wal"`). Unset values keep the SQLite/sqlx defaults.

- Constructors for options types that need required values: `FixedWindowOptions::new`, `SlidingWindowOptions::new`, `TokenBucketOptions::new`, `ConcurrencyOptions::new` (`rustnx-web`), `CreateProjectOptions::new` / `with_workspace_root` (`rustnx-core`), and `JwtBearerOptions::new(decoding_key, algorithm)` (`rustnx-auth`) for keys other than an HS256 secret. `ServiceProviderOptions::with_validate_on_build` (`rustnx-hosting`).

### Changed

- **Performance (`rustnx-web`)**: `FromBody<T>` deserializes valid JSON with plain `serde_json` and runs the path-tracking deserializer only to describe an error (same error paths and codes). In a paired A/B on `post_json` this cuts CPU per request by about 7%, to within ~1% of Axum.
- **Performance**: per-route body-size metadata is only resolved for requests that actually carry a body; W3C trace/span ids are drawn from a per-thread `getrandom` buffer (one syscall per many request spans instead of two per request); the outbound token bucket is split over 16 shards and no longer allocates for keys it already tracks (`max_entries` is now an approximate per-shard cap).
- **Breaking (all crates)**: the public options and settings structs are now `#[non_exhaustive]`, so new fields can be added in minor releases without breaking code. Code outside RustNX can no longer build them with a struct literal, including `..Default::default()`; start from `Default::default()` or the type's constructor and assign the fields. Fields stay public and readable. Affected: `HttpServerOptions`, `AntiforgeryOptions`, `AntiforgeryTokenOptions`, `CookieOptions`, `ForwardedHeadersOptions`, `HttpLoggingOptions`, `ExceptionHandlerOptions`, `FixedWindowOptions`, `SlidingWindowOptions`, `TokenBucketOptions`, `ConcurrencyOptions` (`rustnx-web`); `HostApplicationBuilderSettings`, `HostOptions`, `BackgroundServiceOptions`, `BackoffOptions`, `ServiceProviderOptions`, `LoggingOptions` (`rustnx-hosting`); `JwtBearerOptions` (`rustnx-auth`); `DbContextOptions` (`rustnx-data`); `OpenApiOptions`, `ScalarOptions` (`rustnx-openapi`); `HealthCheckOptions` (`rustnx-health-checks`); `CircuitBreakerOptions` (`rustnx-resilience`); `TelemetryOptions` (`rustnx-telemetry`); `CreateProjectOptions` (`rustnx-core`). This also covers the new `HttpServerOptions::per_core_workers` field.
- **Breaking (all crates)**: registration APIs that took an options value now take a closure that configures the defaults, as `configure_server`, `add_cors` and `add_rate_limiter` already did (the ASP.NET Core `AddX(o => ...)` shape): `WebApplication::builder_with_settings`, `WebApplicationBuilder::with_settings`, `HostApplicationBuilder::with_settings`, `WebApplication::use_http_logging_with`, `RateLimiterOptions::add_fixed_window_limiter` / `add_sliding_window_limiter` / `add_token_bucket_limiter` / `add_concurrency_limiter`, `HostServiceCollectionExt::add_background_service_with_options`, `ScalarWebApplicationExt::map_scalar_with`, `DataServiceCollectionExt::add_db_context`, and `AntiforgeryServiceCollectionExt::add_antiforgery`. To pass an existing value, assign it: `|o| *o = options`.

  ```rust
  // before
  let builder = WebApplication::builder_with_settings(HostApplicationBuilderSettings {
      environment_name: Some("Staging".into()),
      ..Default::default()
  });
  rl.add_fixed_window_limiter("api", FixedWindowOptions { permit_limit: 100, window: Duration::from_secs(60) });
  services.add_db_context(DbContextOptions::new("postgres://localhost/app"));
  // after
  let builder = WebApplication::builder_with_settings(|s| s.environment_name = Some("Staging".into()));
  rl.add_fixed_window_limiter("api", |o| {
      o.permit_limit = 100;
      o.window = Duration::from_secs(60);
  });
  services.add_db_context(|o| o.connection_string = "postgres://localhost/app".into());
  ```

  `map_health_checks_with`, `build_with_options`, `with_circuit_breaker` and `add_jwt_bearer` still take a value, as their ASP.NET Core and Polly counterparts do.
- **Breaking (`rustnx-web`)**: the closure-based `add_*_limiter` methods panic at registration when a required limit (`permit_limit`, `window`, `segments_per_window`, `token_limit`, `tokens_per_period`, `replenishment_period`) is left at zero, instead of building a limiter that never limits. The limiter types' `new` constructors are unchanged.
- **Breaking (`rustnx-openapi`)**: `ScalarOptions` builder methods (`with_title`, `with_theme`, `with_openapi_url`, `with_custom_css`, `with_cdn_url`, `with_configuration`) take `&mut self` and return `&mut Self`, like `OpenApiOptions` and `AntiforgeryOptions`, so they chain inside `map_scalar_with("/docs", |o| { o.with_title("API"); })`. Chains on an owned value (`ScalarOptions::new().with_title(..)`) no longer compile; bind it first (`let mut o = ScalarOptions::new(); o.with_title(..);`).
- **Breaking (all crates)**: the minimum supported Rust version is now 1.88 (was declared as 1.85, but the code already used let chains and the `time` dependency already required 1.88). CI checks it with a 1.88 toolchain and now runs clippy and tests with `--all-features`, which also builds feature-gated tests.
- **Behavior (`rustnx-data`)**: `DbContextOptions::default()` now has `max_connections = 10`, the value `DbContextOptions::new` already used for real databases (it was `1`). Options built from `Default`, including `add_db_context_from_configuration` without a `MaxConnections` key, now get a pool of 10. Unshared in-memory SQLite still uses a single connection.
- Bumped the workspace and internal crate versions to `0.10.0`. Paired CPU/request vs `0.9.2` (8 interleaved blocks, c=256): unchanged within noise on GET scenarios (`-0.1%…+1.2%`), `-5.9%` on `post_json`; raw HTTP responses are identical to `0.9.2` (22/22).

## [0.9.2] - 2026-12-10

### Changed

- **Performance (`rustnx-web`)**: Remove per-request rebuilds and cross-worker contention in the request path. Endpoint handlers and middleware chains are built once at registration; route metadata is shared instead of deep-cloned; `Next` indexes a shared middleware slice; `RequestContext` lives behind a single `Arc`, so clones no longer copy the `HeaderMap`; each connection gets its own child `CancellationToken`, so requests no longer lock the server-wide token. Paired CPU/request vs `0.9.1`: `-13%` (post_json) to `-20%` (middleware_5); dhat: `12 -> 7` allocations/request on `GET /plaintext`. Raw HTTP responses are byte-identical to `0.9.1` for success and error paths.
- **Behavior (`rustnx-web`)**: Without a `request_timeout`, the `CancellationToken` a handler receives is now scoped to its connection instead of being a clone of the server-wide shutdown token. Cancelling it in a handler no longer cancels the whole server's shutdown token; server shutdown still cancels every connection's token.
- Bumped the workspace and internal crate versions to `0.9.2`.

## [0.9.1] - 2026-12-09

### Changed

- **Performance (`rustnx-web`, `rustnx-hosting`)**: Reduce per-request heap allocations in the HTTP request path. The peer address is stored as `Option<IpAddr>` and formatted lazily; `RequestContext` network info, items, lifecycle hooks, and trace id are allocated lazily; the DI request scope is skipped when the container has no scoped (or disposable non-singleton) services; and routes dispatch directly when no global middleware is present. dhat: `~30.1 -> ~12.0` allocations/request on `GET /plaintext`; paired CPU/request improvement of `7.5%–15.2%` across benchmark scenarios.
- Bumped the workspace and internal crate versions to `0.9.1`.

## [0.9.0] - 2026-12-09

### Added

- **Stateless HMAC-SHA256 Antiforgery & Cookie helpers (`rustnx-web`, `rustnx-openapi`)**:
  - Added `cookie` module (`SameSite`, `CookieOptions`, `parse_cookie_values`, `format_set_cookie`, `append_set_cookie`).
  - Added `Antiforgery`, `AntiforgeryOptions`, `AntiforgeryTokenOptions`, `AntiforgeryTokenSet`, `AntiforgeryFilter`, and `AntiforgeryServiceCollectionExt::add_antiforgery` with `>= 32`-byte signing keys, automatic `__Host-` cookie prefix + `Secure` on HTTPS, `SameSite=Strict`, `Cache-Control: no-store`, cookie reuse across tabs, token rotation, session/custom binding, `X-CSRF-Token` header & `application/x-www-form-urlencoded` `__RequestVerificationToken` extraction, and constant-time MAC verification (`subtle::ConstantTimeEq`).
  - Added `WebApplicationBuilder::add_antiforgery`, `WebApplication::use_antiforgery`, `WebApplication::is_antiforgery_enabled`, and `require_antiforgery()` / `ignore_antiforgery()` on `RouteHandlerBuilder` and `RouteGroup`.
  - Integrated antiforgery metadata into `rustnx-openapi` to automatically document required `X-CSRF-Token` header parameters and `403 ProblemDetails` responses on protected non-safe endpoints.
- **Batch `ServiceInstaller` & `Configuration` forwarding (`rustnx-hosting`, `rustnx-web`)**:
  - Added `ServiceInstaller` implementations for heterogeneous tuples `(A, B)`..`(A..L)`, `[I; N]`, `Vec<I>`, and `Option<I>`.
  - Added `ServiceCollection::{install_with_config, install_all, install_all_with_config}`, `HostApplicationBuilder::{install, install_with_config}`, and `WebApplicationBuilder::{install, install_with_config}` forwarding `Configuration`.

### Changed

- **Breaking (`rustnx-hosting`)**: `ServiceInstaller::install` now takes `(self, services: &mut ServiceCollection, configuration: Option<&Configuration>)`.
- Bumped the workspace and internal crate versions to `0.9.0`.

## [0.8.2] - 2026-12-08

### Fixed

- **Empty `tracing` layer list no longer silences logs (`rustnx-hosting`)**: Updated `init_logging_with_layers` to skip attaching an empty `Vec<BoxedTracingLayer>` (`(!layers.is_empty()).then_some(layers)`), preventing `tracing_subscriber`'s `Vec<L>::register_callsite` from returning `Interest::never()` and suppressing all `tracing` events (`info!`, `warn!`, `error!`) when no extra layers (such as `TelemetryLayer`) are registered.

### Changed

- Bumped the workspace and internal crate versions to `0.8.2`.

## [0.8.1] - 2026-12-08

### Fixed

- **Automatic `TelemetryLayer` composition (`rustnx-hosting`, `rustnx-telemetry`)**: Added `LoggingServiceCollectionExt::add_tracing_layer` and `init_logging_with_layers`, updated `HostApplicationBuilder::build()` to build the DI provider and attach registered `tracing` layers before installing the global subscriber, and wired `add_telemetry` to register `TelemetryLayer` automatically so `builder.services().add_telemetry(...)` + `builder.try_build()` no longer collides with global `tracing_subscriber` initialization.

### Changed

- Bumped the workspace and internal crate versions to `0.8.1`.

## [0.8.0] - 2026-12-08

### Added

- **W3C `traceparent` correlation (`rustnx-web`)**: `RequestContext::trace_identifier()` now extracts and validates incoming W3C `traceparent` headers (`00-<32-hex-trace-id>-<16-hex-span-id>-<2-hex-flags>`), correlating logs and `ProblemDetails.traceId` across services before falling back to `rustnx-{seq:016x}`.
- **Resilience & fault tolerance (`rustnx-resilience`, `rustnx::resilience`)**: Polly-modeled composable `ResiliencePipeline` (`Fallback -> Retry -> CircuitBreaker -> Timeout`) with `CancellationToken` integration, constant/linear/exponential backoff with jitter, sliding-window `CircuitBreakerHandle` with `manual_trip()` / `manual_reset()` chaos controls, and `ServiceCollection::add_resilience` DI registration (`ResilienceRegistry`).
- **Telemetry & Studio waterfall (`rustnx-telemetry`, `rustnx::telemetry`)**: `ServiceCollection::add_telemetry`, `WebApplication::use_telemetry` (W3C `traceparent` propagation, `X-Trace-Id` response headers, HTTP spans, and request metrics), `TelemetryLayer` (`tracing_subscriber::Layer` with bounded ring buffer + broadcast stream), `map_metrics` Prometheus text exposition, and `map_telemetry` live SSE waterfall streaming / JSON snapshot.

### Changed

- Bumped the workspace and internal crate versions to `0.8.0`, and added `resilience` and `telemetry` features to the `rustnx` facade (included in `full`).

## [0.7.0] - 2026-12-08

### Added

- **Web response ergonomics (`rustnx-web`)**: `Results::bytes` for buffered binary bodies with an explicit content type, `Results::stream_with_headers` for streamed responses that also need headers such as `Cache-Control`, and `From<Infallible> for WebError` so infallible streams can use `Results::stream` directly.
- **Workspace CLI feedback (`rustnx-cli`)**: `workspace init` now creates `Cargo.toml`, `rustnx.toml`, `AGENTS.md`, `.agents/skills/rustnx/SKILL.md`, `rust-toolchain.toml`, `.gitignore`, and the `apps/` / `crates/` layout (defaulting members to `apps/*` and `crates/*`), with checklist output. `ref add` / `ref remove` now show source, target, manifest, and dependency details; `graph` prints a `Workspace Project Graph` heading, package kinds, and per-project dependency/dependent details.
- **Server-Sent Events (`rustnx-web`)**: `Results::sse` for generic `Stream` sources, `Results::sse_from_broadcast` / `Results::sse_from_mpsc` for Tokio channels, `SseEvent` / `IntoSseEvent` / `IntoSseStream`, and `SseResponse::with_event_name` / `with_keep_alive` / `with_cancellation`. SSE responses set `text/event-stream; charset=utf-8`, `Cache-Control: no-cache`, and `X-Accel-Buffering: no`; broadcast lag is logged and skipped.
- **Static file serving (`rustnx-web`)**: `WebApplication::map_static` / `RouteGroup::map_static` serve a canonicalized filesystem root with streamed bodies, inferred content types, `Content-Length`, `index.html` directory resolution, and traversal/symlink-escape protection.
- **Embedded assets (`rustnx-web`)**: dependency-free `AssetProvider` / `Asset` core with `WebApplication::map_assets`, `RouteGroup::map_assets`, and SPA `map_fallback_to_file`. Keys use relative paths with `index.html` resolution, content types can be overridden per asset, and responses include `Content-Length`. Optional `rust-embed` and `include-dir` adapters are exposed through matching `rustnx` facade features (`include_dir` bytes are copied per response), and `Asset::with_cache_control` sets a per-asset `Cache-Control` header.
- **Singleton instance alias (`rustnx-hosting`)**: `ServiceCollection::add_singleton_instance` as an explicit-lifetime alias for `add_instance`.
- **Configurable `BackgroundService` supervision (`rustnx-hosting`)**: `BackgroundServiceOptions`, `RestartPolicy` (`Never` / `OnFailure` / `Always`), `RestartExhaustedBehavior` (`StopHost` / `LogOnly`), `BackoffOptions`, and `add_background_service_with_options`. Supports early-completion handling, cancellation-aware exponential backoff with jitter, consecutive restart budgets with stable-run reset, and per-service error/exhaustion policy while preserving existing `add_background_service` defaults.

### Changed

- **Hosting lifecycle semantics (`rustnx-hosting`)**: `HostOptions::shutdown_timeout` now applies per hosted service instead of one global deadline, so a slow or failing service no longer prevents earlier services from being stopped. `startup_timeout` remains a single deadline for the whole startup phase, and `HostedService::start` now documents that a failed or cancelled start must clean up its own partial resources. Singleton validation and disposal order are deterministic and follow registration order.
- Bumped the workspace and internal crate versions to `0.7.0`.

### Fixed

- **Static & asset route registration (`rustnx-web`)**: `RouteHandlerBuilder` now applies metadata, authorization/CORS/rate-limit attributes, and endpoint filters to all routes registered by `map_static`, `map_assets`, and `map_fallback_to_file` (not just the wildcard route). `static_files::route_patterns` also separates exact (`base`, `base/`) and wildcard (`base/{*path}`) routes so sibling prefixes such as `/assets-v2` are not captured.
- **SSE broadcast stream (`rustnx-web`)**: `BroadcastSseSource` now reuses its heap future allocation across messages via `tokio_util::sync::ReusableBoxFuture`.
- **Web bind diagnostics (`rustnx-web`)**: `WebApplication::bind` now reports the requested socket address in bind failures, for example `failed to bind 127.0.0.1:3000: ...`, instead of a bare `Io(Os { ... })` debug value.
- **Background service observability**: errors from `BackgroundService::execute()` are now logged when `BackgroundServiceExceptionBehavior::Ignore` is set, and early normal completion is logged as a warning. Non-panic task cancellation is logged, and provider disposal is covered by the same per-service shutdown timeout.

## [0.6.2] - 2026-12-08

### Added

- **OpenAPI 3.1 generation (`rustnx-openapi`, `rustnx::openapi`)**: Typed `api_*` routes that capture request/response schemas automatically, a document-scoped `schemars` registry with `#/components/schemas/...` `$ref` components, reusable/recursive/generic schema support, fail-closed name-collision handling, strict undocumented-schema checks, per-endpoint docs overrides, and JSON export through `export_openapi` / `export_openapi_strict`.
- **Scalar API Reference UI**: Optional `openapi-scalar` facade feature (or `scalar` on `rustnx-openapi`) with `map_scalar_api_reference`, configurable OpenAPI/CDN URLs, and automatic exclusion of the UI route from the generated document.
- **AI-discoverability documentation**: Added root `llms.txt` and a task-oriented `skills/rustnx/` package with references and runnable examples for coding agents.

### Changed

- Bumped the workspace and internal crate versions to `0.6.2`.

## [0.6.1] - 2026-12-07

### Added

- **Unified `rustnx` facade crate (`crates/rustnx`)**: Official primary entry point re-exporting `rustnx::{hosting, web, auth, data, health_checks, prelude}` behind optional feature flags (`web` enabled by default, plus `auth`, `health-checks`, `data`, `data-sqlite`, `data-postgres`, `data-mysql`, and `full`).

### Changed

- **Official documentation & scaffolding**: Updated `README.md` (Quick Start, badge, crates list), `docs/quick-start.md`, and the `rustnx new webapi` template (`crates/core/src/scaffold.rs`) to use `rustnx` and `rustnx::web::*` as the primary public API.

## [0.6.0] - 2026-12-07

### Added

- **Query no-tracking controls (`rustnx-data`)**: `QueryTrackingBehavior` (`TrackAll` / `NoTracking`), `DbContextOptions::with_query_tracking_behavior`, `DbContext::{query_tracking_behavior, set_query_tracking_behavior, tracked_count, state_of}`, `DbSet::{as_no_tracking, as_tracking, find_no_tracking}`, and `DbQuery::as_tracking`.
- **Explicit transactions, savepoints, & nested Unit of Work (`rustnx-data`)**: `DbTransaction` (`begin_transaction`, `create_savepoint`, `rollback_to_savepoint`, `release_savepoint`, `commit`, `rollback`, drop rollback cleanup), automatic per-`save_changes` savepoints (`auto_savepoints_enabled`), participating nested `DbContext::unit_of_work` (SQL savepoints + `ChangeTracker` snapshots + cancellation guard), and isolated `DbContext::unit_of_work_new` (`RequiresNew`).
- **Migration hardening & diagnostics (`rustnx-data`, `rustnx-cli`)**:
  - Atomic per-step execution (`up`/`down` + `__rustnx_migrations` update in a single transaction) protected by database-level migration locks (PostgreSQL advisory lock, MySQL per-database `GET_LOCK`, SQLite `BEGIN IMMEDIATE`) with `Migrator::with_lock_timeout` and `Migrator::with_lock_key`.
  - SHA-256 `Migration::checksum`, audit columns (`checksum`, `applied_at`, `execution_ms`) with automatic upgrade of legacy `__rustnx_migrations` tables, `AppliedMigration`, `Migrator::applied_migration_records`, `Migrator::plan_migrate`, and `Migrator::status_detailed` (`MigrationState::{Applied, Pending, ChecksumMismatch, Missing}`).
  - Non-transactional migration opt-out (`Migration::transactional` / `-- rustnx:no-transaction`), DDL lock-queue & statement timeout protection (`with_statement_timeout`, `with_ddl_lock_timeout`), and `SchemaManager::defer_foreign_keys` (`Migration::defer_foreign_keys` / `-- rustnx:defer-foreign-keys`).
  - CLI `rustnx db` flags & diagnostics: `status` (`[applied]`, `[pending]`, `[checksum mismatch]`, `[missing]`), `migrate` (`--dry-run`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`, `--allow-out-of-order`, `--allow-missing-applied`, `--no-verify-checksums`), and `rollback` (`--steps`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`), plus structured `tracing` logs.
- **ASP.NET Core `ConfigurationSection` helpers (`rustnx-hosting`)**: `exists()`, `get_section(key)`, and `get_children()`.

### Security & Safety

- **Transaction poison protection**: if an internal savepoint rollback fails in `DbContext`, the active transaction is marked poisoned and refuses further SQL operations or commits (`DataError::Transaction`) until rolled back.
- **Fail-closed migration integrity**: duplicate/invalid IDs, tampered checksums (`with_verify_checksums`), missing applied migrations (`with_allow_missing_applied`), out-of-order pending migrations (`with_allow_out_of_order`), and orphaned `.down.sql` files are rejected by default; `scaffold_sql_migration` now uses `create_new(true)` to prevent overwriting existing files.
- **Data safety & health masking (`rustnx-data`)**:
  - `ChangeTracker::update` preserves `EntityState::Added` after `add` so `INSERT` executes with updated values; `DbContext::save_changes` returns `DataError::ConcurrencyConflict` (and rolls back) if an `UPDATE`/`DELETE` affects 0 rows.
  - Unshared in-memory SQLite (`sqlite::memory:`, `:memory:`, `mode=memory` without `cache=shared`) pools clamp to 1 persistent connection (`DbContextOptions::default().max_connections == 1`).
  - `DatabaseHealthCheck` hides raw database error messages from public health check payloads by default (logged via `tracing::warn!`; opt-in via `.with_error_details(true)`).
  - `DbQuery::order_by` / `try_order_by` validate column names against `E::columns()`, rejecting unmapped columns with `DataError::InvalidEntity`.

### Changed

- **ASP.NET Core-style `Configuration` & binder (`rustnx-hosting`)**: `Configuration` now uses a dual-node (`value` + `children`) model so OS scalar environment variables (such as Linux `MAIL=/var/mail/<user>`) coexist cleanly with nested configuration sections (`Mail:Host`), env variables preserve raw strings (preventing leading-zero truncation), env loading is sorted deterministically with ASCII case-insensitive prefix matching, numeric array indices sort numerically, and `bind` / `bind_root` deserialize structs and enum variants case-insensitively across `snake_case`, `PascalCase`, and `SCREAMING_SNAKE_CASE`.

## [0.5.0] - 2026-12-06

### Security

- **Request scope disposal**: the per-request DI scope is now disposed after `on_completed` callbacks, including when the request is aborted, so `add_scoped_disposable` / `add_transient_disposable` services are no longer leaked.
- **Graceful shutdown on `SIGTERM`**: `WebApplication::run` and `WebServer::run` now stop gracefully on `SIGINT` and `SIGTERM` (previously only Ctrl+C, so containers were killed without draining). New `rustnx_hosting::shutdown_signal()`.
- **Slow-client protection**: new `HttpServerOptions::header_read_timeout` (default 30s, enforced by hyper's timer), `body_read_timeout` (default 30s, returns `408 Request Timeout` via `WebError::RequestTimeout`), and `max_connections` (default 10 000).
- **Resilient accept loop**: `accept()` errors such as `EMFILE` are logged and retried with backoff instead of stopping the server without a graceful shutdown.
- **CORS**: `allow_any_origin()` combined with `allow_credentials()` is rejected at build time (`InvalidCorsPolicy`, `CorsPolicy::validate`, `CorsPolicyBuilder::try_build`, `CorsOptions::validate`).
- **Exception detail masking**: `ExceptionHandlerOptions::include_details` now defaults to `false` (enabled automatically only when `environment.is_development()`), and fallback 500 errors are logged via `tracing::error!`.
- **Forwarded headers hardening**: `use_forwarded_headers()` now inspects all header lines right-to-left for `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host`, and RFC 7239 `Forwarded`, and requires non-empty `allowed_hosts` before accepting forwarded hosts.
- **Fail-closed authorization & fallback policy**: routes marked with `.require_authorization()`, `.require_role()`, or `.require_authorization_policy()` now fail startup validation (`WebApplication::start_host` / `validate`) and fail closed at request time if `use_authorization()` was omitted. Added `AuthorizationBuilder::set_fallback_policy` / `AuthorizationService::with_fallback_policy`.
- **Connection abort before singleton disposal**: `WebServer` tracks active connection tasks in a `JoinSet`, aborts remaining connections if `shutdown_drain_timeout` expires, and awaits task exit before calling `stop_host()` and disposing singletons.
- **Lifecycle timeouts & background panic handling**: `HostOptions` adds `startup_timeout` (default 30s); `Host::start`, `Host::stop`, and `ServiceProvider::dispose` are bounded by `startup_timeout` / `shutdown_timeout`; panics in `BackgroundService::execute()` are caught via a monitored `JoinHandle` and trigger host shutdown under `StopHost`.
- **Bounded rate-limiter stores & IPv6 `/64` partitioning**: `FixedWindowLimiter`, `SlidingWindowLimiter`, and `TokenBucketLimiter` now perform periodic expired eviction and enforce a configurable `max_entries` LRU cap (`DEFAULT_MAX_RATE_LIMIT_PARTITIONS = 10_000`); default IP partitioning groups IPv6 clients by `/64` prefix.
- **Singleton transient disposal ownership**: transient `AsyncDispose` dependencies resolved while building a singleton (even lazily from a child scope) are now owned by and disposed with the root `ServiceProvider`.
- **Untrusted `x-remote-addr` removed**: `WebApplication::handle_with_peer_and_shutdown` no longer falls back to the client-supplied `x-remote-addr` header when `peer_addr` is `None`.
- **Preflight CORS endpoint metadata**: `Router::route_with_preflight` / `RouteMatch::Options` now resolve target endpoint metadata from `Access-Control-Request-Method`, so `OPTIONS` preflight honors `.require_cors_policy(...)` and `.disable_cors()`.
- **JWT & API key hardening**: `JwtBearerOptions` enables `validate_nbf` by default, enforces a minimum 32-byte HS256 secret (`MIN_HS256_SECRET_BYTES`, `try_with_hs256_secret`), and parses the `Authorization` scheme case-insensitively; `api_key::constant_time_eq` added and documented for API key comparisons.
- **Mutex poison recovery**: DI container, rate limiter stores, and request context hooks now recover from poisoned mutexes via `unwrap_or_else(|p| p.into_inner())` instead of panicking.

### Changed

- Rebranded the project, crates, and tooling from `tsnx` to `rustnx` (`RustNX`), including `rustnx-*` crates, the `rustnx` CLI binary, `RUSTNX_ENVIRONMENT` / `RUSTNX_PORT`, `__rustnx_migrations`, `https://nxigma.dev/problems/...`, and repository URLs.
- `WebError` gains the `RequestTimeout` variant (408).
- Connection errors are reported through `tracing` instead of `eprintln!`.

## [0.4.0] - 2026-12-03

### Added

- **Authentication & Authorization (`tsnx-auth`)**:
  - `ClaimsPrincipal`, `Claim`, `AuthContextExt` (`user()` / `set_user()`), and declarative `FromUser` extractor.
  - `AuthenticationService`, `JwtBearerHandler` (`JwtBearerOptions`, `issue_hs256_token`), and `ApiKeyHandler` (`ApiKeyOptions`).
  - `AuthorizationPolicy`, `AuthorizationService`, `use_authentication()`, `use_authorization()`, and `require_authorization` / `require_role` / `require_authorization_policy` / `allow_anonymous` metadata extensions on routes and `RouteGroup`.

## [0.3.0] - 2026-12-03

### Added

- **Data Access (`tsnx-data`)**:
  - `DbPool` (`Sqlite`, `Postgres`, `Mysql` via `sqlx::AnyPool`), `DbContextOptions`, `Entity`, `ChangeTracker`, `DbSet<E>`, and fluent `DbQuery` (`filter`, `order_by`, `skip`, `take`, `as_no_tracking`, `count`, `any`).
  - Transactional `DbContext::save_changes().await` with automatic rollback on failure and `Scoped` per-request DI registration (`add_db_context`, `add_db_context_from_configuration`).
  - `Migrator` supporting both code-first `Migration` trait and directory-based SQL migrations (`Migrator::from_dir`, `status`), plus `DatabaseHealthCheck`.
- **Compile-Time Migration Codegen (`tsnx-data-build`)**:
  - `build.rs` codegen scanning `.rs` and `.up.sql`/`.down.sql` migrations, validating duplicate versions, computing checksums, and emitting `OUT_DIR/migration_registry.rs` (`tsnx_data::include_migrations!()`).
- **CLI Database Migrations (`tsnx-cli`)**:
  - `tsnx db add`, `tsnx db status`, `tsnx db migrate`, and `tsnx db rollback`.

## [0.2.0] - 2026-12-03

### Added

- **Logging (`tsnx-hosting` & `tsnx-web`)**:
  - `LoggingOptions` reading `Logging:LogLevel` from `Configuration` (with `RUST_LOG` override support) and automatic `tracing-subscriber` initialization in `HostApplicationBuilder::build()`.
  - `http_logging_middleware` (`WebApplication::use_http_logging` / `use_http_logging_with`) logging method, path, status code, and latency (`elapsed_ms`).
- **Health Checks (`tsnx-health-checks`)**:
  - `HealthCheck`, `HealthCheckService`, `HealthStatus` (`Healthy` / `Degraded` / `Unhealthy`), tag filtering, and per-check timeouts.
  - `HealthChecksServiceCollectionExt::add_health_checks` and `HealthChecksWebApplicationExt::map_health_checks` / `map_health_checks_with`.

## [0.1.0] - 2026-12-03

### Added

- **`tsnx-core`**:
  - Cargo workspace discovery (`cargo metadata`), topological dependency graph (`petgraph`), and cycle detection.
  - Project scaffolding for `console`, `library`, and `webapi` templates.
  - Manifest editing helpers (`toml_edit`) for workspace initialization, member add/remove, and inter-crate path dependencies.
- **`tsnx-cli` (`tsnx`)**:
  - Commands: `new`, `build`, `run`, `test`, `check`, `restore`, `clean`, `watch`, `graph`, `workspace` (`init`, `list`, `add`, `remove`), and `ref` (`add`, `remove`, `list`).
- **`tsnx-hosting`**:
  - Dependency Injection container with `Singleton`, `Scoped`, and `Transient` lifetimes, trait-object registration (`dyn Trait`), multi-registration (`get_all`), `Token<T>`, `ServiceInstaller`, build-time validation (`validate_on_build`), and reverse-order `AsyncDispose`.
  - Layered `Configuration` (`Memory`, `Json`, `EnvironmentVariables`, `CommandLine`) with typed section binding (`bind::<T>`).
  - `Options<T>` pattern with fluent `OptionsBuilder`, configuration binding, validation callbacks, and `StartupValidator`.
  - `HostApplicationBuilder`, `Host`, `HostedService`, `BackgroundService` (with `StopHost` / `Ignore` exception behavior), `HostApplicationLifetime`, and `SIGINT`/`SIGTERM` graceful shutdown.
- **`tsnx-web`**:
  - `WebApplicationBuilder`, `WebApplication`, and `WebServer` integrated with `HostApplicationBuilder` and `Host` lifecycle.
  - Radix routing (`matchit`), `RouteGroup` nesting, automatic `HEAD`/`OPTIONS`/`405 Allow`, and route metadata.
  - Declarative `From*` extractors (`FromRoute`, `FromQuery`, `FromHeader`, `FromBody`, `FromServices`, `FromServicesArc`), `RequestContext` / `HttpContext`, and `Results` (`json`, `text`, `created`, `stream`, `problem`).
  - Composable middleware pipeline, `CorsOptions`, `ForwardedHeadersOptions`, `RateLimiterOptions` (Fixed Window, Token Bucket, Concurrency), `EndpointFilter`, `ExceptionHandlerPipeline`, and RFC 9457 Problem Details.

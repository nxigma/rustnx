# RustNX v0.12.0 Roadmap — EF Core-Style Data Model & Typed Queries

- **Status:** Implemented in 0.12.0. Deviation: `add_db_context` now always takes the context type (`::<()>` keeps the untyped options) because the type cannot be inferred from the closure; see `CHANGELOG.md`.
- **Date:** 2026-12-19
- **Scope:** `rustnx-data` (data-only)
- **Design:** [ADR 0002](./decisions/0002-ef-core-style-data-model-and-typed-queries.md)

## Summary

v0.12.0 turns `rustnx-data` from a hand-written `Entity` plus a string-based query builder into an EF Core-style model and typed query layer. The release adds a proc-macro crate, typed column handles, fluent model configuration, application contexts with typed `DbSet` fields, typed filters/ordering/projection/grouping/streaming, set-based writes, dirty-field tracking, optimistic concurrency, `SaveChangesInterceptor`, and global query filters.

Everything in this release must remain testable on in-memory SQLite. Native database types, `Include`, and migrations generated from model snapshots stay in 0.13.0.

## Goals

- Make column names and query types compile-time checked.
- Replace the single concrete context with application contexts that can use several databases.
- Give the model enough metadata for future migration diffing, value converters, relations, and concurrency checks.
- Keep hand-written `Entity` implementations compiling during 0.12.
- Preserve the existing `DbContext` transaction, savepoint, unit-of-work, and migration behavior.

## Non-goals (0.12.0)

- Driver-specific `DbPool` dispatch and `ValueConverter` for PostgreSQL `UUID`, `TIMESTAMPTZ`, `JSONB`, or custom domains.
- `Include` / split queries and navigations used inside projections.
- Migrations generated from model snapshots and schema diffing.
- Static asset pipeline, `TypedResults`, unified OpenAPI routing, auth polish, or `--affected` orchestration.

## Design decisions

### D1. `DbSet<E>` owns its context handle

`DbSet<E>` drops its lifetime parameter and stores an `Arc<ContextInner>` (the shared pool, tracker, active transaction, and model). `DbContext::set::<E>()` returns an owned `DbSet<E>`, and `DbQuery<E>` owns or clones that handle.

Consequences:

- A derived context can expose public fields: `pub orders: DbSet<Order>`.
- `DbSet` and `DbQuery` become `Clone` and can be moved into spawned tasks.
- This is a breaking change for code that names `DbSet<'a, E>` or `DbQuery<'a, E>` explicitly. Internal call sites and tests are updated in the same change.
- `DbContext` keeps its public methods; only the returned handle shape changes.

### D2. `#[derive(DbContext)]` generates typed fields and a `DbContextBase` impl

The concrete `DbContext` type keeps its name. The new trait is named `DbContextBase` so the type and trait do not collide. The derive macro is still named `DbContext`.

```rust
#[derive(DbContext)]
pub struct AppDbContext {
    pub customers: DbSet<Customer>,
    pub orders: DbSet<Order>,
    pub order_items: DbSet<OrderItem>,
}

impl OnModelCreating for AppDbContext {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_default_schema("sales");
    }
}
```

The derive generates:

- `impl DbContextBase for AppDbContext` with `new(core: DbContext)` and access to the inner context.
- Field initializers that call `core.set::<T>()`.
- An `OnModelCreating` call during construction, after the core is built and before the context is handed to DI.

### D3. Options are keyed per context type

`DbContextOptions` becomes generic with a default parameter, `DbContextOptions<T = ()>`, so existing `DbContextOptions` code keeps working. `add_db_context::<T>(|o| ...)` registers:

- `Options<DbContextOptions<T>>`,
- a `ContextPool<T>` wrapper (a type-keyed `DbPool`),
- a scoped `T` built from the pool and options.

`ContextPool<T>` avoids token-name collisions while still giving each context its own pool. The untyped `add_db_context` remains the shortcut for a plain `DbContext` and `DbContextOptions<()>`.

### D4. Typed columns replace column-name strings

The derive generates one associated constant per mapped column:

```rust
impl Order {
    pub const ID: Column<Order, i64> = Column::new("id");
    pub const CUSTOMER_ID: Column<Order, i64> = Column::new("customer_id");
    pub const STATUS: Column<Order, String> = Column::new("status");
}
```

`Column<E, T>` produces a `ColumnExpr<E>` with `eq`, `ne`, `gt`, `ge`, `lt`, `le`, `like`, `ends_with`, `is_null`, `and`, and `or`. The query DSL accepts only `ColumnExpr<E>` for entity `E`; a column from another entity is a compile error.

### D5. 0.12 stays on `sqlx::AnyPool` primitives

Typed columns are limited to the Rust types `sqlx::Any` can bind today (`i64`, `f64`, `bool`, `String`, `Vec<u8>`, and the time types already enabled). The ADR's `Decimal` example is illustrative; native decimal and PostgreSQL/MySQL types arrive with `ValueConverter` in 0.13.0. Navigation fields are skipped from columns and metadata until 0.13.0.

## Milestones

### Phase 0 — Sync and design sign-off (0.5–1 day)

- Fast-forward the working tree to `origin/main` (v0.11.0 plus ADR 0002).
- Mark ADR 0002 `Accepted` and record D1–D5 here and in the ADR.
- Confirm the breaking-change note for `DbSet`/`DbQuery` lifetimes.

Acceptance: local `main` is at `origin/main`; ADR status is `Accepted`; this roadmap is linked from the README.

### Phase 1 — Macro crate, metadata, and `#[derive(Entity)]` (3–4 days)

Deliverables:

- New crate `crates/data-macros` (`proc-macro2`, `quote`, `syn 2`), re-exported by `rustnx-data` as `rustnx_data::{Entity, DbContext, FromRow}` and available through `rustnx::data`.
- `crates/data/src/model.rs` with `EntityMetadata`, `ColumnMetadata`, `KeyMetadata`, `IndexMetadata`, `RelationMetadata`, `DeleteBehavior`, and `PropertyConfig`.
- `Entity` trait grows `fn metadata() -> EntityMetadata` with a default built from `TABLE_NAME`, `KEY_COLUMN`, and `columns()`, so hand-written impls keep compiling.
- `Column<E, T>` and `ColumnExpr<E>` in `crates/data/src/column.rs`.
- `#[derive(Entity)]` parsing:
  - `#[entity(table = "...")]`,
  - `#[key]` on one field or several fields (composite key tuple),
  - `#[column(name = "...", max_length = ..., precision = ..., scale = ..., skip)]`,
  - `#[concurrency_token]`,
  - `#[navigation]` (field is not a column in 0.12).
- Generated `Entity` impl, `Key` tuple type, `key_value`, `columns`, `to_values`, `from_row`, and typed column constants.

Acceptance:

- Derive works for single and composite keys.
- `Option<T>` columns are nullable in metadata and round-trip as `NULL`.
- A hand-written `Entity` impl from 0.11 still compiles and queries.
- `trybuild` covers a missing `#[key]`, an unknown column type, and a duplicate column name.

### Phase 2 — Fluent model configuration (2–3 days)

Deliverables:

- `EntityTypeConfiguration`, `EntityTypeBuilder<E>`, `PropertyBuilder<E, T>`, and `ModelBuilder` in `crates/data/src/model_builder.rs`.
- Configuration methods: `property`, `has_precision`, `has_max_length`, `has_index`, `has_key` (composite), `has_default_schema`.
- Relations declared but not yet used by queries: `has_one`, `with_many`, `has_foreign_key`, `on_delete`.
- Model validation: duplicate table names, unknown columns, an index over an unmapped column, and a relation with a missing foreign key return `DataError::InvalidEntity`.
- Model cache keyed by context `TypeId`; `OnModelCreating` runs once per context type.

Acceptance: configuration builds the expected `EntityMetadata`; invalid configuration fails with `InvalidEntity`; tests cover indexes, precision/max length, composite keys, and relation declarations.

### Phase 3 — Derived contexts and multi-database DI (3–5 days)

Deliverables:

- `DbContextBase` trait and `#[derive(DbContext)]` as described in D2.
- `DbContextOptions<T = ()>` and `ContextPool<T>` registration as described in D3.
- `add_db_context::<T>(|o| ...)` and `add_db_context_from_configuration::<T>(section)`; the untyped variants stay.
- Scoped context lifetime; `DbContext::new` remains available for tests and manual wiring.
- Model construction and `OnModelCreating` wired into the derived constructor.

Acceptance:

- Two derived contexts resolve from DI with different SQLite connection strings and do not share a tracker or pool.
- The untyped `add_db_context` path still resolves `DbContext` as before.
- Configuration binding works for `DbContextOptions<T>` without a `serde` bound regression.

### Phase 4 — Typed queries (4–6 days)

Deliverables:

- `DbQuery::filter(ColumnExpr<E>)`, `order_by(Column<E, T>)`, `order_by_desc`, and `then_by`.
- Projection:
  - `.select((Order::ID, Order::STATUS))` into tuples,
  - `#[derive(FromRow)]` for named DTOs,
  - a `Projection` trait shared by tuples and DTOs.
- `group_by(Column<E, T>)` with `count`, `sum`, `avg`, `min`, and `max` aggregates, plus `having`.
- `.stream()` returning `impl Stream<Item = Result<E>>` (add `futures-core`); `to_list`, `first_or_default`, and `count` keep their behavior.
- Reusable query fragments as extension traits, documented with the `CustomerQueries::active` example from the ADR.
- SQL snapshot tests for SQLite using the existing `DbBackend::build_select` path.

Acceptance:

- A typed filter on the wrong entity or a mismatched value type fails to compile.
- Projection, grouping, aggregates, and streaming run against in-memory SQLite.
- Generated SQL for representative queries matches the expected snapshots.

### Phase 5 — Writes and concurrency (3–4 days)

Deliverables:

- `DbSet::upsert` and `upsert_many` using `ON CONFLICT` for SQLite/PostgreSQL and `ON DUPLICATE KEY UPDATE` for MySQL.
- `execute_update` and `execute_delete` set-based operations built from a `ColumnExpr` and a column/value assignment.
- Dirty-field tracking:
  - `EntityEntry` stores original and current values,
  - `Modified` updates only changed columns,
  - unchanged entities produce no statement,
  - typed `NULL` equality is handled explicitly.
- `#[concurrency_token]`: `WHERE key AND token = original` on update/delete, returning `DataError::ConcurrencyConflict` when zero rows match. The token is user-managed in 0.12 (no automatic increment).

Acceptance:

- Upsert inserts a new row and updates an existing one.
- Set-based update/delete affect the expected rows without loading entities.
- A partial update changes only the modified columns (asserted via SQL or a trigger).
- A stale concurrency token returns `ConcurrencyConflict` and rolls back.

### Phase 6 — Pipeline hooks and global filters (2–3 days)

Deliverables:

- `SaveChangesInterceptor` with `before_save`, `after_save`, `before_command`, and `after_command`, using boxed futures like `MigrationFuture`; no new async-trait dependency unless required.
- Interceptor registration through `DbContextOptions` / DI, with deterministic order.
- Global query filters:
  - `ModelBuilder::has_query_filter::<E>(...)`,
  - filter factories receive a `FilterContext` with access to the context's request-scoped values,
  - `DbSet::query()` applies filters by default,
  - `.ignore_query_filters()` bypasses them.
- Soft-delete and multi-tenant examples in tests.

Acceptance:

- Hooks fire in registration order and see the expected statement count.
- A global filter is applied to `to_list`, `count`, `first_or_default`, and `stream`, and is skipped by `.ignore_query_filters()`.
- Two tenants see only their rows in the multi-tenant test.

### Phase 7 — Documentation, examples, and release (2–3 days)

Deliverables:

- Rewrite `docs/data.md` around the derived model and typed DSL, keeping migration/transaction sections.
- Add `crates/data/examples/typed_queries.rs`.
- Update `README.md` (0.12.0 section links this roadmap; 0.13.0 remains), `llms.txt`, the workspace crate map (`rustnx-data-macros`), and the `skills/rustnx` data reference.
- Update ADR 0002 status and link this roadmap.
- Add `CHANGELOG.md` 0.12.0 with Added / Changed / Breaking sections.
- Bump the workspace and every internal crate to `0.12.0`; refresh `Cargo.lock`.
- Run `cargo fmt --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, and `cargo doc --workspace --all-features --no-deps`.
- Tag `v0.12.0` after CI is green.

## Testing strategy

- Integration tests run on in-memory SQLite, matching the existing `crates/data/tests/data.rs` setup.
- New test files: `derive_entity.rs`, `model_configuration.rs`, `multiple_contexts.rs`, `typed_queries.rs`, `writes.rs`, `interceptors.rs`.
- Compile-fail tests use `trybuild` for macro diagnostics and type mismatches.
- Backward-compatibility tests keep a hand-written `Entity` and the existing untyped `add_db_context` path.
- SQL snapshots assert generated statements for filters, ordering, projection, grouping, upsert, partial update, and concurrency checks.
- CI runs the full workspace with `--all-features`, as 0.10.0 established.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| `DbSet`/`DbQuery` lifetime removal breaks public signatures | Land the refactor as the first data PR, update every internal call site, and document the migration in `CHANGELOG.md`. |
| `DbContext` type/trait name collision | Keep the struct `DbContext`; name the trait `DbContextBase`; the derive macro remains `DbContext`. |
| Generic `DbContextOptions<T>` breaks `serde` or `add_options` inference | Use a default `T = ()`, `PhantomData`, and explicit `serde(bound)`; test configuration binding. |
| Per-context pool registration collides in DI | Register a type-keyed `ContextPool<T>` wrapper instead of shared token names. |
| `sqlx::Any` cannot bind `Decimal`/native types | Restrict 0.12 columns to supported primitives; defer `ValueConverter` to 0.13.0. |
| Dirty tracking mis-handles `NULL` or unchanged values | Store typed `sea_query::Value`s and test `NULL`/`Some` transitions explicitly. |
| Global filters need runtime tenant values | Pass a `FilterContext`; start with request-scoped values and a static soft-delete filter. |
| Async interceptors are not object-safe | Use boxed futures (`Pin<Box<dyn Future + Send>>`) like `MigrationFuture`. |
| Macro compile time and MSRV | Keep `syn`/`quote` in the new proc-macro crate only; verify with the 1.88 toolchain. |

## Out of scope

- 0.13.0: driver-specific `DbPool`, `ValueConverter`, `Include`/split queries, navigations in projections, model snapshots and migration generation.
- Later: static asset manifest and precompression, `TypedResults` and unified OpenAPI routing, auth polish, affected-package build orchestration.

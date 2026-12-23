# ADR 0002: EF Core-Style Data Model & Typed Queries

- **Status:** Accepted; implemented in 0.12.0 (native types in 0.13.0, relations in queries in 0.14.0, model-driven migrations in 0.15.0)
- **Date:** 2026-12-19 (updated 2026-12-20 to match the 0.12.0 implementation)
- **Implementation:** [v0.12.0 roadmap](../roadmap-v0.12.0.md)

## Context

`rustnx-data` has a working `DbContext` (a concrete struct), `ctx.set::<E>()` returning `DbSet`, a state-only `ChangeTracker`, `add_db_context` registering a singleton `DbPool` and a scoped `DbContext`, and SQL / `SchemaManager` migrations with locking, checksums, and timeouts. Every query runs through `sqlx::AnyPool`.

Compared with EF Core, four things are missing, and most of the ORM roadmap depends on them:

- **Model metadata.** `Entity` is implemented by hand (`TABLE_NAME`, a single `KEY_COLUMN`, `columns()`, `to_values()`, `from_row(&AnyRow)`). There is no equivalent of `IEntityTypeConfiguration<T>` / `OnModelCreating`: precision, max length, indexes, foreign keys, relations, converters, and concurrency tokens exist only in migration SQL. Migration diffing, `Include`, value converters, and concurrency checks all need this metadata.
- **Application contexts.** There is no `class AppDbContext : DbContext` with typed `DbSet` properties, and `DbContextOptions` is not per context, so an application gets one database.
- **Typed queries.** `DbQuery::filter` takes a raw `sea_query::SimpleExpr` and `order_by` takes a column name string, so typos and type mismatches surface at runtime. There is no projection (`Select`), `GroupBy`, aggregates, or `Include`.
- **Native types.** `AnyPool` binds primitives only, so PostgreSQL `UUID`, `TIMESTAMPTZ`, `JSONB`, and custom domain types cannot round-trip faithfully.

C# builds LINQ queries from *expression trees*: the compiler hands EF the syntax of `c => c.IsActive`, which EF translates to SQL. Rust closures are opaque, so a direct port of LINQ is impossible. Diesel and SeaORM show the established alternative: typed column values generated from the entity type.

## Decision

### 1. Model metadata from `#[derive(Entity)]` plus a fluent `EntityTypeBuilder`

The derive generates the `Entity` impl and a typed column handle per field (`Order::TOTAL_AMOUNT: Column<Order, Decimal>`). Simple settings use attributes, like EF data annotations; anything structural uses a fluent configuration, like `IEntityTypeConfiguration<T>`. Handles replace C# lambdas, so a misspelled column fails to compile.

```rust
#[derive(Entity, Clone)]
#[entity(table = "orders")]
pub struct Order {
    #[key]
    pub id: i64,
    pub customer_id: i64,
    #[column(max_length = 32)]
    pub status: String,
    pub total_amount: Decimal,
    #[concurrency_token]
    pub version: i32,
    #[navigation]
    pub customer: Option<Customer>,
    #[navigation]
    pub items: Vec<OrderItem>,
}

impl EntityTypeConfiguration for Order {
    fn configure(b: &mut EntityTypeBuilder<Order>) {
        b.property(Order::TOTAL_AMOUNT).has_precision(18, 2);
        b.has_index((Order::CUSTOMER_ID, Order::CREATED_AT));
        b.has_one(Order::CUSTOMER)
            .with_many(Customer::ORDERS)
            .has_foreign_key(Order::CUSTOMER_ID)
            .on_delete(DeleteBehavior::Restrict);
    }
}
```

Composite keys are supported (`b.has_key((A, B))`). Hand-written `Entity` impls keep compiling during 0.12; the derive becomes the documented path.

### 2. Application contexts with `#[derive(DbContext)]`

Rust has no reflection, so `ApplyConfigurationsFromAssembly` becomes the field list: the derive applies each entity's `EntityTypeConfiguration` and builds the model once per context type.

```rust
#[derive(DbContext)]
pub struct AppDbContext {
    pub customers: DbSet<Customer>,
    pub orders: DbSet<Order>,
    pub order_items: DbSet<OrderItem>,
}

impl OnModelCreating for AppDbContext {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_default_schema("sales"); // optional, model-wide
    }
}

builder.services().add_db_context::<AppDbContext>(|o| { /* connection string */ });
```

`add_db_context::<T>` keys options per context type (`DbContextOptions<T>`), so several contexts and databases can coexist. The type is always required, like `AddDbContext<TContext>`: `add_db_context::<DbContext>` registers a plain `DbContext`, and `add_db_context::<()>` keeps the pre-0.12 untyped options (see section 6).

### 3. Typed query DSL instead of LINQ lambdas

| LINQ | RustNX |
|---|---|
| `.Where(c => c.IsActive && c.Email.EndsWith("@x"))` | `.filter(Customer::IS_ACTIVE.eq(true).and(Customer::EMAIL.ends_with("@x")))` |
| `.OrderBy(c => c.Name)` / `.OrderByDescending(...)` | `.order_by(Customer::NAME)` / `.order_by_desc(...)` |
| `.Select(o => new { o.Id, o.Status })` | `.select((Order::ID, Order::STATUS))` into a tuple or a `#[derive(FromRow)]` DTO |
| `.Select(o => new { o.Id, o.Customer.Name })` | `.select((Order::ID, Order::CUSTOMER.then(Customer::NAME)))` (0.14.0) |
| `o.Items.Sum(i => i.Quantity)` | `Order::ITEMS.sum(OrderItem::QUANTITY)` (correlated subquery, 0.14.0) |
| `.GroupBy(o => o.CustomerId).Select(g => ...)` | `.group_by(Order::CUSTOMER_ID).select((Order::CUSTOMER_ID, Order::TOTAL_AMOUNT.sum(), count::<Order>()))` |
| `.Include(o => o.Items)` / `.AsSplitQuery()` | `.include(Order::ITEMS)`, always split (0.14.0); filtered `Include` / `ThenInclude` via `.include_with(Order::ITEMS, \|q\| ...)` |
| `.FirstOrDefaultAsync(o => o.Id == 10)` | `.filter(Order::ID.eq(10)).first_or_default()` |
| `.ExecuteUpdateAsync(s => s.SetProperty(o => o.Status, "x"))` | `.execute_update(\|s\| { s.set(Order::STATUS, "x"); })` |
| `.IgnoreQueryFilters()` / `.ToQueryString()` | `.ignore_query_filters()` / `.to_query_string()?` |

Type errors (comparing an `i64` column with a string, reading a `Decimal` sum into a `String`) fail at compile time, where EF fails at runtime with "could not be translated". The cost is longer syntax, no anonymous types, and only the operations the DSL offers. A closure-syntax macro (`filter!(|c| c.is_active && ...)`) may be added later on top of the DSL, never instead of it.

### 4. `IQueryable<T>` vs `IEnumerable<T>`: no new abstraction

`DbQuery<E>` is the `IQueryable<T>`: a builder that runs nothing until `to_list` / `first_or_default` / `count`. `Vec<E>` and `Iterator` are the `IEnumerable<T>`. `DbQuery` does not implement `Iterator` and `filter` accepts only column expressions, so EF's classic accident (filtering a whole table in memory through an `IEnumerable`) cannot happen silently: materializing needs an explicit `.to_list().await?`.

- Add `.stream()` returning `impl Stream<Item = Result<E>>` (EF `AsAsyncEnumerable`) for large results.
- Reusable query fragments are traits on `DbQuery` (the C# extension-method pattern on `IQueryable`), documented rather than abstracted:

  ```rust
  trait CustomerQueries { fn active(self) -> Self; }
  impl CustomerQueries for DbQuery<Customer> {
      fn active(self) -> Self { self.filter(Customer::IS_ACTIVE.eq(true)) }
  }
  ```

- Projection produces a separate builder, `DbSelectQuery<E>`, whose terminals are generic over the result type (`to_list::<P>()`, `first_or_default::<P>()`, `stream::<P>()`). Grouping stays on `DbQuery`. The two builders share no `Queryable` trait: no caller has needed to abstract over them, so it is not added in 0.12.

### 5. Phasing

The derive is built before driver-specific dispatch on purpose: dispatch changes `Entity::from_row`, and once entities come from the derive that change lands in one macro instead of every hand-written impl.

- **0.12.0:** model metadata and `#[derive(Entity)]` (attributes, `EntityTypeConfiguration`, composite keys, relations declared but not yet used by queries); `#[derive(DbContext)]`, `ModelBuilder`, `add_db_context::<T>`; typed filters, ordering, projection to tuples/DTOs, `GroupBy` and aggregates, `.stream()`; `upsert` / `upsert_many`, `execute_update` / `execute_delete`; dirty-field tracking with partial `UPDATE` and `#[concurrency_token]`; `SaveChangesInterceptor` and global query filters with `.ignore_query_filters()`. Everything is testable with in-memory SQLite, as today.
- **After 0.12.0**, the remaining work is split in three releases (decided 2026-12-20) so each stays reviewable and relations do not wait for migration generation:
  - **0.13.0:** driver-specific `DbPool` dispatch, `DbValue` and `ValueConverter` (PostgreSQL `UUID`, `TIMESTAMPTZ`, `JSONB`, custom types), PostgreSQL and MySQL in CI ([v0.13.0 roadmap](../roadmap-v0.13.0.md)).
  - **0.14.0:** `Include` with split queries, `include_with`, and navigation expressions in filters, ordering, and projections ([v0.14.0 roadmap](../roadmap-v0.14.0.md)).
  - **0.15.0:** model snapshots and schema diffing that generate migrations.

### 6. Implementation decisions for 0.12.0

These refine the sketch above and are binding for the 0.12.0 release; see the [roadmap](../roadmap-v0.12.0.md).

- **`DbSet<E>` is owned.** `DbContext` became a cheap `Clone` handle over shared state (pool, change tracker, active transaction, model, filter values, interceptors), and `DbSet<E>` / `DbQuery<E>` hold a clone instead of a borrow, so a derived context can expose `pub orders: DbSet<Order>`. This is a breaking change for code that names `DbSet<'a, E>` or `DbQuery<'a, E>` explicitly.
- **The context trait is `DbContextBase`.** The concrete `DbContext` type keeps its name; the derive macro stays `#[derive(DbContext)]` and implements `DbContextBase`.
- **Options are per context type, and the type is required.** `add_db_context::<T>` registers `Options<DbContextOptions<T>>`, a type-keyed `ContextPool<T>`, and a scoped `T`. The plan kept an untyped `add_db_context(|o| ...)`, but with `DbContextOptions<T = ()>` the type cannot be inferred from the closure, so every call names it: `::<AppDbContext>`, `::<DbContext>` (options `DbContextOptions<DbContext>`, scoped plain `DbContext`), or `::<()>` (untyped `DbContextOptions`, the pre-0.12 registration).
- **The derives find the data crate.** Generated code names `::rustnx_data`, a renamed dependency, or `::rustnx::data`, read from the caller's `Cargo.toml`, so `#[derive(Entity)]` works through the facade without importing `rustnx_data`.
- **0.12.0 stays on `sqlx::AnyPool` primitives.** The `Decimal` example above is illustrative; native types and `ValueConverter` remain 0.13.0 work. Navigation fields are not mapped to columns yet. A known gap: the `Any` driver decodes SQLite booleans as integers, so `bool` fields cannot be loaded on SQLite; documented, fixed by driver dispatch in 0.13.0.
- **Partial updates from original values.** Entities loaded by tracked queries keep their original values; `UPDATE` sets only changed columns and an unchanged entity sends no statement. Detached entities passed to `update` write every column.
- **Concurrency tokens are checked, not generated.** Updates and deletes add `WHERE key AND token = original`; the application (or an interceptor) updates the token value. `remove` of an untracked entity checks the token it carries.
- **Set-based writes stay explicit.** `execute_update` / `execute_delete` run immediately, do not touch tracked entities, and reject `skip`, `take`, `group_by`, and `having` instead of guessing at backend-specific SQL.
- **Interceptors use boxed futures.** `SaveChangesInterceptor` methods return `Pin<Box<dyn Future + Send>>` (like `MigrationFuture`) so the trait stays object-safe without `async-trait`. Command hooks cover every write path, including `upsert` and set-based writes. `before_save` can edit pending entities through `for_each_entry` (typed values stored as `sea_query::Value`); state changes are limited to `Deleted` → `Modified` (soft delete) and `Modified` → `Deleted`, because moving to `Unchanged` would mark unsaved values as saved. Edited values do not flow back into the caller's structs.
- **Global filters fail closed.** Filters are closures stored in the cached model; per-request values (tenant, user) are set on the context with `set_filter_value` and read through `FilterContext`. A filter that `require`s a missing value fails the query rather than dropping the condition. Filters apply to `find` and set-based writes too, so a tenant cannot update or delete another tenant's rows; `to_query_string()` therefore returns `Result`.

## Consequences

- New proc-macro crate (`rustnx-data-macros`) re-exported by `rustnx-data`, published in lockstep (14 crates from 0.12.0); `syn` / `quote` were already in the dependency graph, and `toml` (parse only) reads the caller's manifest.
- `Entity` grows metadata methods. Hand-written impls keep working in 0.12 through defaults; 0.13 changes `from_row` and is a breaking release for them.
- Typed column handles become the public vocabulary shared by configuration, queries, `execute_update`, and migrations.

## Open Questions

- **CI databases for 0.13.0:** resolved in the [v0.13.0 roadmap](../roadmap-v0.13.0.md) (D6): PostgreSQL and MySQL service containers, SQLite-only by default for local runs.
- **Single-query `Include`:** whether to offer JOIN-based loading next to split queries, given Cartesian explosion on collections.
- **Closure-syntax macro:** worth it only if the DSL proves too verbose in practice. Exact LINQ syntax is out of reach without expression trees (`==` and `&&` cannot return expressions). The likely shape is a `query!` macro that rewrites closure syntax over field proxies (`|o| o.total >= 1000 && o.status == "paid"`) into DSL calls, as an optional layer that keeps the DSL as the source of truth.

# ADR 0002: EF Core-Style Data Model & Typed Queries

- **Status:** Accepted; implemented in 0.12.0 (relations in queries, native types, and model-driven migrations remain for 0.13.0)
- **Date:** 2026-12-19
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

`add_db_context::<T>` keys options per context type (`DbContextOptions<T>`), so several contexts and databases can coexist. The untyped `add_db_context(|o| ...)` stays as the shortcut for a plain `DbContext`.

### 3. Typed query DSL instead of LINQ lambdas

| LINQ | RustNX |
|---|---|
| `.Where(c => c.IsActive && c.Email.EndsWith("@x"))` | `.filter(Customer::IS_ACTIVE.eq(true).and(Customer::EMAIL.ends_with("@x")))` |
| `.OrderBy(c => c.Name)` / `.OrderByDescending(...)` | `.order_by(Customer::NAME)` / `.order_by_desc(...)` |
| `.Select(o => new { o.Id, o.Customer.Name, ... })` | `.select((Order::ID, Order::CUSTOMER.then(Customer::NAME), ...))` into a tuple or a `#[derive(FromRow)]` DTO |
| `o.Items.Sum(i => i.Quantity)` | `Order::ITEMS.sum(OrderItem::QUANTITY)` (correlated subquery) |
| `.GroupBy(o => o.CustomerId).Select(g => ...)` | `.group_by(Order::CUSTOMER_ID).select((Order::CUSTOMER_ID, Order::TOTAL_AMOUNT.sum(), count()))` |
| `.Include(o => o.Items)` / `.AsSplitQuery()` | `.include(Order::ITEMS)` / `.as_split_query()` |
| `.FirstOrDefaultAsync(o => o.Id == 10)` | `.first_or_default(Order::ID.eq(10))` |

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

- A shared `Queryable` trait is introduced only if projection and grouping produce separate builder types.

### 5. Phasing

The derive is built before driver-specific dispatch on purpose: dispatch changes `Entity::from_row`, and once entities come from the derive that change lands in one macro instead of every hand-written impl.

- **0.12.0:** model metadata and `#[derive(Entity)]` (attributes, `EntityTypeConfiguration`, composite keys, relations declared but not yet used by queries); `#[derive(DbContext)]`, `ModelBuilder`, `add_db_context::<T>`; typed filters, ordering, projection to tuples/DTOs, `GroupBy` and aggregates, `.stream()`; `upsert` / `upsert_many`, `execute_update` / `execute_delete`; dirty-field tracking with partial `UPDATE` and `#[concurrency_token]`; `SaveChangesInterceptor` and global query filters with `.ignore_query_filters()`. Everything is testable with in-memory SQLite, as today.
- **0.13.0:** driver-specific `DbPool` dispatch and `ValueConverter` (PostgreSQL `UUID`, `TIMESTAMPTZ`, `JSONB`, custom types); `Include` with split queries and navigations inside projections; model snapshots and schema diffing that generate migrations.

### 6. Implementation decisions for 0.12.0

These refine the sketch above and are binding for the 0.12.0 release; see the [roadmap](../roadmap-v0.12.0.md).

- **`DbSet<E>` is owned.** It drops its lifetime parameter and stores an `Arc` to the shared context state, so a derived context can expose `pub orders: DbSet<Order>`. `DbContext::set::<E>()` returns the owned handle. This is a breaking change for code that names `DbSet<'a, E>` or `DbQuery<'a, E>` explicitly.
- **The context trait is `DbContextBase`.** The concrete `DbContext` type keeps its name; the derive macro stays `#[derive(DbContext)]` and implements `DbContextBase`.
- **Options are per context type.** `DbContextOptions<T = ()>` keeps the untyped path working. `add_db_context::<T>` registers `Options<DbContextOptions<T>>`, a type-keyed `ContextPool<T>`, and a scoped `T`.
- **0.12.0 stays on `sqlx::AnyPool` primitives.** The `Decimal` example above is illustrative; native types and `ValueConverter` remain 0.13.0 work. Navigation fields are not mapped to columns yet.
- **Concurrency tokens are checked, not generated.** Updates and deletes add `WHERE key AND token = original`; the application updates the token value.

## Consequences

- New proc-macro crate (`rustnx-data-macros`) re-exported by `rustnx-data`; `syn` / `quote` are already in the dependency graph.
- `Entity` grows metadata methods. Hand-written impls keep working in 0.12 through defaults; 0.13 changes `from_row` and is a breaking release for them.
- Typed column handles become the public vocabulary shared by configuration, queries, `execute_update`, and migrations.

## Open Questions

- **CI databases for 0.13.0:** native types and driver dispatch need PostgreSQL (and MySQL) services in CI; SQLite alone cannot verify them.
- **Single-query `Include`:** whether to offer JOIN-based loading next to split queries, given Cartesian explosion on collections.
- **Closure-syntax macro:** worth it only if the DSL proves too verbose in practice.

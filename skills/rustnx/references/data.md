# Data Access and Migrations

Module: `rustnx::data` (enable one backend: `data-sqlite`, `data-postgres`, or `data-mysql` on `rustnx`).

Canonical doc: `docs/data.md`.

The layer is built on `sqlx` (`AnyPool`) and `sea-query` and follows EF Core: `#[derive(Entity)]`, `#[derive(DbContext)]` contexts with `DbSet<E>` fields, typed `DbQuery` (LINQ equivalent), `ChangeTracker`, interceptors, global query filters, `DbTransaction`, and `Migrator`. Runnable tour: `cargo run -p rustnx-data --example typed_queries`.

## Entities and Model

```rust
use rustnx::data::{DbSet, Entity, EntityTypeBuilder, EntityTypeConfiguration, ModelBuilder, OnModelCreating};

#[derive(Debug, Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer: String,
    #[column(max_length = 16)]
    status: String,
    total_cents: i64,
    #[concurrency_token]
    version: i64,
    deleted_at: Option<i64>,
}

impl EntityTypeConfiguration for Order {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder.has_index((Order::CUSTOMER, Order::STATUS));
    }
}

#[derive(rustnx::data::DbContext)]
struct ShopDb {
    orders: DbSet<Order>,
}

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_query_filter::<Order>(|_| Ok(Order::DELETED_AT.is_null()));
    }
}
```

- `#[derive(Entity)]` needs `#[entity(table = "...")]` and at least one `#[key]` (several for a composite key). Field attributes: `#[column(name, max_length, precision, scale, converter)]`, `#[column(skip)]`, `#[concurrency_token]`, `#[navigation]` (`Option<T>`, `Option<Box<T>>` for self-references, `Vec<T>`; see Relations).
- Each field gets a typed column constant in `SCREAMING_SNAKE_CASE` (`Order::TOTAL_CENTS`); `Option<T>` fields are nullable.
- `EntityTypeConfiguration` is EF `IEntityTypeConfiguration<T>` (`property(..).has_max_length / has_precision`, `has_index`, `has_unique_index`, `has_key`, `has_one(..).with_many(..).has_foreign_key(..).on_delete(..)`).
- `#[derive(DbContext)]` adds every `DbSet` field's entity (with its configuration) to a model built once per context type; `OnModelCreating` is optional. The derive adds `new(DbContext)`, `core()`, `pool()`, `set::<E>()`, `model()`; don't define methods with those names.
- Hand-written `impl Entity` still works; get typed columns with `Column::<E, T>::new("name")`.
- `sqlx::Any` limits columns to primitives (integers, floats, `String`, `bool`, `Vec<u8>`, `Option`). On SQLite `bool` fields cannot be loaded: use `i64` flags or `Option<i64>` timestamps.

## Register the Context

```rust
use rustnx::data::DataServiceCollectionExt;
use rustnx::web::{FromServices, Results, WebApplication};

let mut builder = WebApplication::builder();
builder.services().add_db_context::<ShopDb>(|options| {
    options.connection_string = "sqlite::memory:".to_string();
});
let mut app = builder.build();

app.map_get("/orders", |FromServices(db): FromServices<ShopDb>| async move {
    let orders = db.orders.to_list().await.unwrap();
    Results::json(rustnx::web::StatusCode::OK, &orders.len())
})?;
```

- The context type is required: `add_db_context::<ShopDb>` (options `DbContextOptions<ShopDb>`, singleton `ContextPool<ShopDb>`, scoped `ShopDb`), `add_db_context::<DbContext>` (scoped plain `DbContext`), or `add_db_context::<()>` (untyped `DbContextOptions`, pre-0.12 behavior). `add_db_context(|o| ...)` without a type does not compile.
- Database types RustNX does not know (PostGIS `geometry`, extension types): implement `CustomColumnType` (`store_type(backend)`, `encode`, `decode` with `row.raw_bytes(column)`, and `parameter_cast(backend)` when PostgreSQL cannot infer the parameter type, `Some("geometry")`) and use the type as a normal entity field. Unsupported backends (`store_type` → `None`) fail when the context is built. Do not model such columns as read-only projections or raw-SQL-only tables. See docs/data.md → Custom Column Types.
- Domain types: derive `DbValue` on newtypes and unit enums (`#[db_value(rename_all = "snake_case")]` or `#[db_value(repr = i32)]`), or implement `ValueConverter` with `#[column(converter = ...)]` for external types.
- Native types: enable `data-uuid`, `data-chrono`, `data-time`, `data-decimal`, `data-json` on `rustnx` (or `uuid`, `chrono`, `time`, `decimal`, `json` on `rustnx-data`).
- Raw `sqlx` access: use `pool.as_sqlite()`, `pool.as_postgres()`, or `pool.as_mysql()`. Hand-written `Entity::from_row` takes `&DbRow`.
- One context type per database; each has its own options and pool. Bind from configuration with `add_db_context_from_configuration::<ShopDb>("Database")`.
- Scoped contexts are one unit of work + `ChangeTracker` per request. `DbContext`, `DbSet`, and `DbQuery` are cheap `Clone` handles (no lifetimes).
- Options: pool of 10 by default (unshared in-memory SQLite clamps to one connection), `query_tracking_behavior`, `add_interceptor(...)`, and SQLite pragmas `options.sqlite.journal_mode = Some(SqliteJournalMode::Wal)`, `synchronous`, `busy_timeout_ms`.

## Typed Queries

```rust
use rustnx::data::{FromRow, count};

let top: Vec<(i64, i64)> = db.orders.query()
    .filter(Order::STATUS.eq("paid").and(Order::TOTAL_CENTS.ge(1000)))
    .order_by_desc(Order::TOTAL_CENTS)
    .take(10)
    .select((Order::ID, Order::TOTAL_CENTS))
    .to_list()
    .await?;

#[derive(FromRow)]
struct CustomerTotal { customer: String, orders: i64, revenue: i64 }

let totals: Vec<CustomerTotal> = db.orders.query()
    .group_by(Order::CUSTOMER)
    .having(count::<Order>().ge(2))
    .select((Order::CUSTOMER, count::<Order>(), Order::TOTAL_CENTS.sum()))
    .to_list()
    .await?;
```

- `DbQuery<E>` is the `IQueryable`: nothing runs until `to_list`, `first_or_default`, `count`, `any`, or `stream`.
- Filters: `eq ne gt ge lt le is_null is_not_null like starts_with ends_with`, combined with `.and` / `.or`; `ilike` on PostgreSQL only (`UnsupportedBackend` elsewhere). Keyset pagination: `row((Order::TOTAL, Order::ID)).lt((total, id))` with both columns ordered descending. Entity and value types are checked at compile time.
- Ordering takes columns, aggregates, or navigation values: `order_by`, `order_by_desc`, `then_by`, `then_by_desc`; `try_order_by("name", Order::Asc)` for run-time names.
- `col.is_in([..])` / `col.not_in([..])` (empty list: no rows / all rows); negate any predicate with `.not()` or `!`.
- `select` projects into tuples (up to 12) or `#[derive(FromRow)]` structs (fields in select order); projections are never tracked. Aggregates: `count::<E>()`, `col.sum() / avg() / min() / max() / count() / count_distinct()`; compare two aggregates with `le_expr(..)` etc. `case().when(pred, value).otherwise(value)` works in `select`, `having`, and ordering.
- `.stream()` yields rows as they arrive (EF `AsAsyncEnumerable`); `.to_query_string()?` returns the SQL.
- Reusable fragments: an extension trait implemented for `DbQuery<Order>`.
- `find` / `find_no_tracking` by key; tracking defaults per context, override with `.as_tracking()` / `.as_no_tracking()`.
- `DataError` does not convert into `WebError`; map it to Problem Details (or implement `IntoResponse` on your own error enum) instead of using `?` in a `WebResult` handler.

## Relations

```rust
impl EntityTypeConfiguration for Order {
    fn configure(b: &mut EntityTypeBuilder<Self>) {
        b.has_one(Order::CUSTOMER).with_many(Customer::ORDERS).has_foreign_key(Order::CUSTOMER_ID);
        b.has_many(Order::ITEMS).has_foreign_key(OrderItem::ORDER_ID); // FK on the target
    }
}

let orders = db.orders.query()
    .include(Order::CUSTOMER)
    .include_with(Order::ITEMS, |q| q.filter(OrderItem::QUANTITY.gt(0)).include(OrderItem::PRODUCT))
    .to_list().await?;
let vip = db.customers.query()
    .filter(Customer::ORDERS.any_where(Order::TOTAL_CENTS.gt(10_000)))
    .order_by_desc(Customer::ORDERS.count())
    .select((Customer::NAME, Customer::ORDERS.sum(Order::TOTAL_CENTS)))
    .to_list::<(String, i64)>().await?;
```

- One-to-one: `has_one(..).with_one(..).has_foreign_key(..)` on the side holding the FK; alternate keys: `.has_principal_key(Product::SKU)`. Misconfiguration fails the model build.
- `include` = EF `Include` + `AsSplitQuery` (one `IN (...)` query per navigation, 1,000 keys per chunk); `include_with` = filtered `Include` / `ThenInclude` (no `skip` / `take` inside). Included rows follow the root's tracking and the target's global filters. Not with `stream()`; projections do not load navigations.
- Navigation expressions (correlated subqueries, target's global filters included): `Order::CUSTOMER.then(Customer::NAME)` (reference only, `NULL` when missing), `ORDERS.count()`, `count_where(p)`, `sum(col)` (0 when empty), `avg/min/max(col)`, `any()`, `any_where(p)`, `all(p)`.

## Writes, Interceptors, and Query Filters

- Tracked entities keep their loaded values: `UPDATE` writes only changed columns; no changes means no statement. `#[concurrency_token]` columns are compared with the loaded value; a stale row fails `save_changes` with `DataError::ConcurrencyConflict` and nothing is saved. Change the token yourself (or in an interceptor).
- `db.orders.upsert(&o)` / `upsert_many(&[..])` run `INSERT ... ON CONFLICT DO UPDATE` immediately; `insert_ignore(&o)` / `insert_ignore_many(&[..])` skip duplicates (`ON CONFLICT DO NOTHING`, MySQL `INSERT IGNORE`) and return rows inserted.
- Row locks inside a transaction: `.for_update()` / `.for_share()`, plus `.skip_locked()` (work queues) or `.no_wait()`. PostgreSQL and MySQL only (SQLite fails the query); not with `include`.
- `query().filter(..).execute_update(|s| { s.set(Order::STATUS, "archived"); })` and `.execute_delete()` are set-based (EF `ExecuteUpdate` / `ExecuteDelete`): no entities loaded, tracker untouched; rejected after `skip` / `take` / `group_by` / `having`.
- `SaveChangesInterceptor` (`before_save`, `after_save`, `before_command`, `after_command`, boxed futures) via `options.add_interceptor(..)` or `DbContext::with_interceptor(..)`. In `before_save`, `event.for_each_entry(|entry| ..)` can `set("updated_at", now)`, `set_column(Order::VERSION, v)`, or `set_state(EntityState::Modified)` on a `Deleted` entry (soft delete). Errors before or during commands roll the save back; `after_save` errors arrive after the commit. Edited values are not copied back into your structs.
- `model.has_query_filter::<E>(|f| ...)` applies to every query, `find`, `count`, `stream`, projections, and `execute_update` / `execute_delete`; skip with `.ignore_query_filters()`. Request values: `db.core().set_filter_value(TenantId(..))`, read with `f.require::<TenantId>()?` (fails the query when missing) or `f.get::<T>()`.

## Unit of Work and Transactions

```rust
async fn persist(db: &ShopDb, new_order: &Order, changed: &Order) -> rustnx::data::Result<()> {
    db.orders.add(new_order);
    db.orders.update(changed);
    db.orders.remove_by_key(&2);
    db.core().save_changes().await?;
    Ok(())
}
```

- `add`, `update`, `remove`, `remove_by_key` record changes; `save_changes()` executes them in one transaction and rolls back on error.
- Updates/deletes affecting zero rows return `DataError::ConcurrencyConflict`.
- `add` then `update` on the same key stays `Added`, so the `INSERT` uses the updated values.
- Explicit transaction: `let tx = db.begin_transaction().await?;` then share it across `DbSet` queries and `save_changes()`, with `create_savepoint`, rollback/release, and `tx.commit().await?`.
- `db.unit_of_work(|uow| async move { ... }).await?` opens a transaction, creates a savepoint for nested calls, flushes on `Ok`, and rolls back only the failing inner scope.
- `db.unit_of_work_new(|isolated| async move { ... }).await?` runs in a fresh `DbContext` with an independent transaction.
- Do not run concurrent `unit_of_work` calls on the same `&DbContext`; use `unit_of_work_new` for isolated concurrent work.
- A failed savepoint rollback poisons the transaction; it cannot commit.

## Migrations

Code-first:

```rust
use rustnx::data::{
    ColumnDef, Migration, MigrationFuture, SchemaManager, Table, col,
};

struct CreateOrdersTable;

impl Migration for CreateOrdersTable {
    fn id(&self) -> &str {
        "20261203_001_create_orders"
    }

    fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            let stmt = Table::create()
                .table(col("orders"))
                .if_not_exists()
                .col(ColumnDef::new(col("id")).big_integer().not_null().primary_key())
                .col(ColumnDef::new(col("customer")).string().not_null())
                .col(ColumnDef::new(col("total_cents")).big_integer().not_null())
                .take();
            schema.create_table(&stmt).await
        })
    }

    fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            let stmt = Table::drop().table(col("orders")).if_exists().take();
            schema.drop_table(&stmt).await
        })
    }
}

let applied = rustnx::data::Migrator::new(pool, vec![Box::new(CreateOrdersTable)])
    .migrate()
    .await?;
```

- Migrations are tracked in `__rustnx_migrations` with checksum, `applied_at`, and `execution_ms`.
- `migrate()` / `rollback_last()` take a database-level lock (PostgreSQL advisory, MySQL `GET_LOCK`, SQLite `BEGIN IMMEDIATE`).
- Configure `with_lock_timeout`, `with_statement_timeout`, `with_ddl_lock_timeout`, `with_lock_key`.
- Override `transactional() -> false` for PostgreSQL `CREATE INDEX CONCURRENTLY` / `VACUUM`.
- SQLite ignores `PRAGMA foreign_keys` inside `BEGIN IMMEDIATE`; override `defer_foreign_keys() -> true` instead.
- Fail-closed by default on duplicate/invalid IDs, checksum mismatch, missing applied migrations, and out-of-order pending migrations.
- Modules sharing one database: one `Migrator` per module with `with_allow_missing_applied(true)` and globally unique (prefixed) IDs; `rollback_last()` then only rolls back that module's own latest migration.

SQL-file migrations:

```rust
let migrator = rustnx::data::Migrator::from_dir(pool, "migrations")?;
let status = migrator.status_detailed().await?;
let plan = migrator.plan_migrate().await?;
migrator.migrate().await?;
```

Use `<id>.up.sql` / `<id>.down.sql` pairs. Put `-- rustnx:no-transaction` or `-- rustnx:defer-foreign-keys` at the top to override per file.

Compile-time discovery:

```rust
// build.rs
rustnx_data_build::generate("src/migrations").unwrap();

// src/main.rs
rustnx::data::include_migrations!();
```

`include_migrations!` requires `use rustnx::data as rustnx_data;` in scope when depending only on `rustnx`.

CLI:

```bash
rustnx db add create_orders
rustnx db status
rustnx db migrate --dry-run
rustnx db migrate
rustnx db rollback --steps 1
```

## Database Health Check

Register `DatabaseHealthCheck::new(pool)` with `rustnx::health_checks` for a `SELECT 1` readiness probe. Raw database errors are logged and hidden from the public payload unless `.with_error_details(true)` is set.

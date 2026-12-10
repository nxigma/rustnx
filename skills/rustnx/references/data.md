# Data Access and Migrations

Module: `rustnx::data` (enable one backend: `data-sqlite`, `data-postgres`, or `data-mysql` on `rustnx`).

Canonical doc: `docs/data.md`.

The layer is built on `sqlx` (`AnyPool`) and `sea-query`: `Entity`, `DbSet<E>`, `ChangeTracker`, fluent `DbQuery`, `DbContext`, `DbTransaction`, and `Migrator`.

## Register the Context

```rust
use rustnx::data::{DataServiceCollectionExt, DbContext};
use rustnx::web::WebApplication;

let mut builder = WebApplication::builder();
builder
    .services()
    .add_db_context(|options| options.connection_string = "sqlite::memory:".to_string());

let mut app = builder.build();
```

- `DbPool` is a singleton; `DbContext` is scoped to one HTTP request (one unit of work + `ChangeTracker`).
- Bind from configuration with `add_db_context_from_configuration("Database")`.
- Unshared in-memory SQLite pools clamp to one persistent connection so queries and transactions share the database.
- `add_db_context(|options| ...)` configures `DbContextOptions` on top of the defaults (pool of 10; unshared in-memory SQLite always uses one connection); set `options.query_tracking_behavior = QueryTrackingBehavior::NoTracking` to change the default tracking.
- SQLite pragmas: `options.sqlite.journal_mode = Some(SqliteJournalMode::Wal)`, `options.sqlite.synchronous = Some(SqliteSynchronous::Normal)`, `options.sqlite.busy_timeout_ms = Some(5_000)` run on every new connection (config keys `sqlite.journal_mode` / `synchronous` / `busy_timeout_ms`); unset keeps SQLite defaults.

## Entity

```rust
use rustnx::data::{Entity, Result, Row};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
struct Order {
    id: i64,
    customer: String,
    total_cents: i64,
}

impl Entity for Order {
    type Key = i64;
    const TABLE_NAME: &'static str = "orders";
    const KEY_COLUMN: &'static str = "id";

    fn key(&self) -> i64 {
        self.id
    }

    fn key_value(key: &i64) -> sea_query::Value {
        (*key).into()
    }

    fn columns() -> &'static [&'static str] {
        &["id", "customer", "total_cents"]
    }

    fn to_values(&self) -> Vec<sea_query::Value> {
        vec![
            self.id.into(),
            self.customer.clone().into(),
            self.total_cents.into(),
        ]
    }

    fn from_row(row: &sqlx::any::AnyRow) -> Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            customer: row.try_get("customer")?,
            total_cents: row.try_get("total_cents")?,
        })
    }
}
```

`Entity::columns` and `to_values` must stay ordered together. A custom entity needs direct `sea-query` and `sqlx` dependencies for `sea_query::Value` and `sqlx::any::AnyRow`; `rustnx::data` re-exports `col`, `ColumnDef`, `Expr`, `Order`, `Table`, and the `Row` trait.

## Querying and Tracking

```rust
use rustnx::data::{DbContext, Expr, col};
use rustnx::web::{FromServices, Results};

app.map_get("/orders", |FromServices(db): FromServices<DbContext>| async move {
    let all = db.set::<Order>().to_list().await.unwrap();
    let one = db.set::<Order>().find(1).await.unwrap();
    let untracked = db.set::<Order>().query()
        .filter(Expr::col(col("customer")).eq("Alice"))
        .order_by("id", rustnx::data::Order::Asc)
        .as_no_tracking()
        .to_list()
        .await
        .unwrap();
    let _ = (one, untracked);
    Results::json(http::StatusCode::OK, &all)
})?;
```

- `find` / `find_no_tracking` by key; `to_list`; `count`; `query()` for fluent filters.
- `order_by` defers column validation to execution (`DataError::InvalidEntity`); `try_order_by` fails immediately.
- `DataError` does not convert into `WebError`; map it to Problem Details (or implement `IntoResponse` on your own error enum) instead of using `?` in a `WebResult` handler.
- Tracking: default per context, override with `.as_tracking()` / `.as_no_tracking()`.

## Unit of Work and Transactions

```rust
async fn persist(db: &DbContext, order: &Order) -> rustnx::data::Result<()> {
    db.set::<Order>().add(&Order { id: 1, customer: "Alice".into(), total_cents: 1500 });
    db.set::<Order>().update(order);
    db.set::<Order>().remove_by_key(&2);
    db.save_changes().await?;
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

# Data Access (`rustnx::data`)

`rustnx::data` (enable `data-sqlite`, `data-postgres`, or `data-mysql` on `rustnx`) provides an `Entity`, `DbSet<E>`, `ChangeTracker`, fluent `DbQuery`, `DbContext`, and `Migrator` layer built on `sqlx` (`AnyPool`) and `sea-query`.

## Registering `DbContext`

```rust
use rustnx::data::{DataServiceCollectionExt, DbContext};
use rustnx::web::{FromServices, Results, WebApplication};

let mut builder = WebApplication::builder();
builder
    .services()
    .add_db_context::<DbContext>(|options| options.connection_string = "sqlite::memory:".to_string());
// Or bind from Configuration ("Database"):
// builder.services().add_db_context_from_configuration::<DbContext>("Database");

let mut app = builder.build();
app.map_post("/orders", |FromServices(db): FromServices<DbContext>| async move {
    db.set::<OrderItem>().add(&OrderItem { id: 1, customer: "Alice".into(), total_cents: 1500 });
    db.save_changes().await.unwrap();
    Results::ok()
})?;
```

`DbPool` is registered as `Singleton` and `DbContext` is registered as `Scoped` (one unit-of-work + `ChangeTracker` per HTTP request). `DbContextOptions::default()` uses `max_connections = 10` and `min_connections = 1`; tune them in `add_db_context(|options| options.max_connections = 20)`. Unshared in-memory SQLite always gets a single connection.

### SQLite pragmas

`options.sqlite` sets `PRAGMA journal_mode`, `synchronous` and `busy_timeout` on every new pool connection. Unset values keep the SQLite/sqlx defaults (`delete`, `full`, 5 s). For a file database written by concurrent requests, WAL with `synchronous = normal` lets readers run alongside a writer:

```rust
use rustnx::data::{SqliteJournalMode, SqliteSynchronous};

builder.services().add_db_context::<DbContext>(|options| {
    options.connection_string = "sqlite://app.db?mode=rwc".to_string();
    options.sqlite.journal_mode = Some(SqliteJournalMode::Wal);
    options.sqlite.synchronous = Some(SqliteSynchronous::Normal);
    options.sqlite.busy_timeout_ms = Some(5_000);
});
```

From configuration (`add_db_context_from_configuration::<DbContext>("Database")`):

```json
{
  "Database": {
    "connection_string": "sqlite://app.db?mode=rwc",
    "sqlite": { "journal_mode": "wal", "synchronous": "normal", "busy_timeout_ms": 5000 }
  }
}
```

`journal_mode` persists in the database file; an in-memory database stays in `memory` mode. The `sqlite` options are ignored for PostgreSQL and MySQL.

## Querying & Change Tracking

- **Querying**: `db.set::<E>().find(id).await?`, `db.set::<E>().to_list().await?`, or fluent `db.set::<E>().query().filter(...).order_by(...).skip(...).take(...).as_no_tracking().to_list().await?`. Both `order_by` and `try_order_by` validate columns against `E::columns()` and reject unmapped columns with `DataError::InvalidEntity`.
- **No-Tracking Shortcuts & Context Default**: Call `db.set::<E>().as_no_tracking()`, `db.set::<E>().find_no_tracking(id)`, or set `options.query_tracking_behavior = QueryTrackingBehavior::NoTracking` in `add_db_context` (or call `DbContext::with_query_tracking_behavior`) for read-heavy contexts, overriding per query with `.as_tracking()`.
- **Unit of Work**: `add`, `update`, `remove`, and `remove_by_key` record `Added`, `Modified`, and `Deleted` states in `ChangeTracker` (`add` followed by `update` on the same key preserves `Added` so `INSERT` still executes with updated values). `db.save_changes().await?` executes all pending statements inside a single SQL transaction, rolling back automatically on error and returning `DataError::ConcurrencyConflict` if an update/delete affects 0 rows. Note: unshared in-memory SQLite (`sqlite::memory:`) pools automatically clamp to 1 persistent connection so queries and transactions share the same in-memory database.

## Explicit Transactions, Savepoints & Nested Unit of Work

- **EF Core-style explicit transaction (`DbTransaction`)**: Call `let tx = db.begin_transaction().await?;` to share a single SQL transaction across `DbSet` queries, `execute_raw()`, and multiple `save_changes()` calls. Use `tx.create_savepoint("sp")`, `tx.rollback_to_savepoint("sp")`, `tx.release_savepoint("sp")`, and `tx.commit().await?`. Automatic savepoints wrap each `save_changes()` inside an open transaction (`auto_savepoints_enabled`, default `true`).
- **Nested Unit of Work (`unit_of_work`)**: `db.unit_of_work(|uow| async move { ... }).await?` opens a transaction on the outer scope, automatically creates a SQL `SAVEPOINT` + `ChangeTracker` checkpoint on nested calls, flushes `save_changes()` on `Ok`, and rolls back only the failing inner scope (plus restores `ChangeTracker`) on `Err`.
- **Isolated transaction (`unit_of_work_new`)**: `db.unit_of_work_new(|isolated_db| async move { ... }).await?` runs work inside a fresh `DbContext` and independent transaction (`RequiresNew`) so audit/side-effect writes can commit even if an outer `unit_of_work` rolls back.
- **Sequential usage & error handling**: A single `DbContext` instance is intended for sequential operations — do not run concurrent nested `unit_of_work` calls (for example via `tokio::join!`) on the same `&DbContext`; use `unit_of_work_new()` when isolated/concurrent scopes are needed. For non-critical inner scopes, handle or log errors explicitly (e.g. `if let Err(err) = ...`) rather than silently discarding them with `let _ =`; if an internal savepoint rollback fails, the active transaction is marked poisoned and cannot commit.

## Migrations & Health Checks

- **Code-first**: Implement `Migration` (`id`, `up`, `down`, optional `transactional()` / `defer_foreign_keys()`) using `SchemaManager` (`create_table`, `drop_table`, `execute`, `defer_foreign_keys`), and run `Migrator::new(pool, migrations).migrate().await?` (tracked in `__rustnx_migrations`). Each `migrate()` / `rollback_last()` step applies DDL and updates `__rustnx_migrations` (`checksum`, `applied_at`, `execution_ms`) atomically in a single transaction while holding a database-level migration lock (PostgreSQL advisory lock, MySQL per-database `GET_LOCK`, or SQLite `BEGIN IMMEDIATE`, configurable via `Migrator::with_lock_timeout` and `Migrator::with_lock_key`). Use `with_statement_timeout` and `with_ddl_lock_timeout` so slow DDL fails fast instead of queueing production traffic. Override `transactional() -> false` (or place `-- rustnx:no-transaction` at the top of a `.sql` migration) for non-transactional operations like PostgreSQL `CREATE INDEX CONCURRENTLY` or `VACUUM`. On SQLite, toggling `PRAGMA foreign_keys` inside a `BEGIN IMMEDIATE` transaction is ignored by SQLite — override `defer_foreign_keys() -> true` (or `-- rustnx:defer-foreign-keys`) to execute `PRAGMA defer_foreign_keys = ON` within the migration transaction. Duplicate/invalid IDs, tampered checksums (`with_verify_checksums`), missing applied migrations (`with_allow_missing_applied`), out-of-order pending migrations (`with_allow_out_of_order`), and orphaned `.down.sql` files are rejected fail-closed by default.
- **Compile-time discovery (`rustnx-data-build`)**: Call `rustnx_data_build::generate("src/migrations").unwrap();` in `build.rs` to validate duplicate versions, sort, compute checksums, and emit `OUT_DIR/migration_registry.rs` (`#[path = "..."]` modules, `MIGRATION_METADATA`, and `migrations()`), then include it with `rustnx::data::include_migrations!()` (bringing `use rustnx::data as rustnx_data;` into scope when depending only on `rustnx`).
- **SQL-file & CLI**: Load `<id>.up.sql` / `<id>.down.sql` pairs via `Migrator::from_dir(pool, "migrations")?` (or inspect/dry-run via `status_detailed()` and `plan_migrate()`, with structured `tracing` migration logs), or manage them from the terminal with `rustnx db add <name>` (fails rather than overwriting existing files), `rustnx db status` (reporting `[applied]`, `[pending]`, `[checksum mismatch]`, and `[missing]`), `rustnx db migrate` (`--dry-run`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`, `--allow-out-of-order`, `--allow-missing-applied`, `--no-verify-checksums`), and `rustnx db rollback` (`--steps`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`).
- Register `DatabaseHealthCheck::new(pool)` with `rustnx::health_checks` for `SELECT 1` readiness probes (raw database error messages are logged via `tracing::warn!` and hidden from public health payloads unless `.with_error_details(true)` is enabled).

# Data Access (`rustnx-data`)

`rustnx-data` provides an `Entity`, `DbSet<E>`, `ChangeTracker`, fluent `DbQuery`, `DbContext`, and `Migrator` layer built on `sqlx` (`AnyPool`) and `sea-query`.

## Registering `DbContext`

```rust
use rustnx_data::{DataServiceCollectionExt, DbContext, DbContextOptions};
use rustnx_web::{FromServices, Results, WebApplication};

let mut builder = WebApplication::builder();
builder
    .services()
    .add_db_context(DbContextOptions::new("sqlite::memory:"));
// Or bind from Configuration ("Database"):
// builder.services().add_db_context_from_configuration("Database");

let mut app = builder.build();
app.map_post("/orders", |FromServices(db): FromServices<DbContext>| async move {
    db.set::<OrderItem>().add(&OrderItem { id: 1, customer: "Alice".into(), total_cents: 1500 });
    db.save_changes().await.unwrap();
    Results::ok()
})?;
```

`DbPool` is registered as `Singleton` and `DbContext` is registered as `Scoped` (one unit-of-work + `ChangeTracker` per HTTP request).

## Querying & Change Tracking

- **Querying**: `db.set::<E>().find(id).await?`, `db.set::<E>().to_list().await?`, or fluent `db.set::<E>().query().filter(...).order_by(...).skip(...).take(...).as_no_tracking().to_list().await?`.
- **No-Tracking Shortcuts & Context Default**: Call `db.set::<E>().as_no_tracking()`, `db.set::<E>().find_no_tracking(id)`, or configure `DbContextOptions::with_query_tracking_behavior(QueryTrackingBehavior::NoTracking)` (or `DbContext::with_query_tracking_behavior`) for read-heavy contexts, overriding per query with `.as_tracking()`.
- **Unit of Work**: `add`, `update`, `remove`, and `remove_by_key` record `Added`, `Modified`, and `Deleted` states in `ChangeTracker`. `db.save_changes().await?` executes all pending statements inside a single SQL transaction, rolling back automatically on any error.

## Migrations & Health Checks

- **Code-first**: Implement `Migration` (`id`, `up`, `down`) using `SchemaManager` (`create_table`, `drop_table`, `execute`), and run `Migrator::new(pool, migrations).migrate().await?` (tracked in `__rustnx_migrations`).
- **Compile-time discovery (`rustnx-data-build`)**: Call `rustnx_data_build::generate("src/migrations").unwrap();` in `build.rs` to validate duplicate versions, sort, compute checksums, and emit `OUT_DIR/migration_registry.rs` (`#[path = "..."]` modules, `MIGRATION_METADATA`, and `migrations()`), then include it with `rustnx_data::include_migrations!()`.
- **SQL-file & CLI**: Load `<id>.up.sql` / `<id>.down.sql` pairs via `Migrator::from_dir(pool, "migrations")?` or manage them from the terminal with `rustnx db add <name>`, `rustnx db status`, `rustnx db migrate`, and `rustnx db rollback`.
- Register `DatabaseHealthCheck::new(pool)` with `rustnx-health-checks` for `SELECT 1` readiness probes.

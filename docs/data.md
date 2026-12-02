# Data Access (`tsnx-data`)

`tsnx-data` provides an `Entity`, `DbSet<E>`, `ChangeTracker`, fluent `DbQuery`, `DbContext`, and `Migrator` layer built on `sqlx` (`AnyPool`) and `sea-query`.

## Registering `DbContext`

```rust
use tsnx_data::{DataServiceCollectionExt, DbContext, DbContextOptions};
use tsnx_web::{FromServices, Results, WebApplication};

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
- **Unit of Work**: `add`, `update`, `remove`, and `remove_by_key` record `Added`, `Modified`, and `Deleted` states in `ChangeTracker`. `db.save_changes().await?` executes all pending statements inside a single SQL transaction, rolling back automatically on any error.

## Migrations & Health Checks

- **Code-first**: Implement `Migration` (`id`, `up`, `down`) using `SchemaManager` (`create_table`, `drop_table`, `execute`), and run `Migrator::new(pool, migrations).migrate().await?` (tracked in `__tsnx_migrations`).
- **Compile-time discovery (`tsnx-data-build`)**: Call `tsnx_data_build::generate("src/migrations").unwrap();` in `build.rs` to validate duplicate versions, sort, compute checksums, and emit `OUT_DIR/migration_registry.rs` (`#[path = "..."]` modules, `MIGRATION_METADATA`, and `migrations()`), then include it with `tsnx_data::include_migrations!()`.
- **SQL-file & CLI**: Load `<id>.up.sql` / `<id>.down.sql` pairs via `Migrator::from_dir(pool, "migrations")?` or manage them from the terminal with `tsnx db add <name>`, `tsnx db status`, `tsnx db migrate`, and `tsnx db rollback`.
- Register `DatabaseHealthCheck::new(pool)` with `tsnx-health-checks` for `SELECT 1` readiness probes.

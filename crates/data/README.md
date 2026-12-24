# rustnx-data

An EF Core-style data layer on sqlx and sea-query: entities and contexts from derives, typed LINQ-like queries, relations and `include`, change tracking with optimistic concurrency, upserts, raw SQL mapped to entities, interceptors, global query filters, transactions, and migrations, for SQLite, PostgreSQL, and MySQL.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `data-postgres` / `data-sqlite` / `data-mysql` feature.

## Install

```toml
[dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
rustnx-data = { version = "0.15", default-features = false, features = ["postgres"] }
```

The default feature is `sqlite`. Each driver feature builds only its sqlx driver and SQL dialect.

## Example

```rust,no_run
use rustnx_data::{DbContext, DbContextOptions, DbPool, DbSet, Entity};

#[derive(Debug, Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    status: String,
    total_cents: i64,
}

#[derive(rustnx_data::DbContext)]
struct ShopDb {
    orders: DbSet<Order>,
}

#[tokio::main]
async fn main() -> rustnx_data::Result<()> {
    let pool = DbPool::connect(&DbContextOptions::new("sqlite://shop.db?mode=rwc")).await?;
    let db = ShopDb::new(DbContext::new(pool))?;

    db.orders.add(&Order { id: 1, status: "paid".into(), total_cents: 4_200 });
    db.core().save_changes().await?;

    let paid = db
        .orders
        .query()
        .filter(Order::STATUS.eq("paid").and(Order::TOTAL_CENTS.gt(1_000)))
        .order_by_desc(Order::TOTAL_CENTS)
        .to_list()
        .await?;
    println!("{paid:?}");
    Ok(())
}
```

In a web application, register the context with `add_db_context::<ShopDb>(...)` and take it as `FromServices<ShopDb>`: one context and change tracker per request.

## What it covers

- **Model:** `#[derive(Entity)]`, `#[derive(DbContext)]`, fluent configuration, composite keys, indexes, relations, value converters, domain types, and custom column types (such as PostGIS `geometry`).
- **Queries:** typed filters, ordering, paging, projections, aggregates, `distinct_on`, navigations in filters, `include`, row locks, and no-tracking queries.
- **Writes:** unit of work with change tracking, concurrency tokens, bulk updates and deletes, `insert_ignore`, and `upsert_on` with inserted/updated counts.
- **Raw SQL:** `sql_query::<Entity>`, `sql_query_as`, `sql_execute`, typed filters rendered for raw SQL with `filter_sql`, and the sqlx pool for anything else.
- **Operations:** interceptors, global query filters, transactions and savepoints, migrations (embedded at compile time with [`rustnx-data-build`](https://crates.io/crates/rustnx-data-build)), and health checks.

Features: `sqlite` (default), `postgres`, `mysql`; column types `uuid`, `chrono`, `time`, `decimal`, `json`.

## Documentation

- [Data guide](https://github.com/nxigma/rustnx/blob/main/docs/data.md)
- [API reference](https://docs.rs/rustnx-data)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT

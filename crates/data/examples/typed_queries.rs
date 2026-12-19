//! A derived context with typed queries, writes, and a soft-delete filter on in-memory SQLite.
//!
//! Run with `cargo run -p rustnx-data --example typed_queries`.

use futures_util::StreamExt;
use rustnx_data::{
    DataServiceCollectionExt, DbSet, Entity, EntityState, EntityTypeBuilder,
    EntityTypeConfiguration, FromRow, InterceptorFuture, ModelBuilder, OnModelCreating, Result,
    SaveChangesEvent, SaveChangesInterceptor, count,
};
use rustnx_hosting::ServiceCollection;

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

#[derive(rustnx_data::DbContext)]
struct ShopDb {
    orders: DbSet<Order>,
}

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        // `DbSet` fields are added to the model with their `EntityTypeConfiguration`.
        // Soft-deleted orders are hidden from every query unless `.ignore_query_filters()`.
        model.has_query_filter::<Order>(|_| Ok(Order::DELETED_AT.is_null()));
    }
}

/// Turns deletes into soft deletes.
struct SoftDelete;

impl SaveChangesInterceptor for SoftDelete {
    fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        Box::pin(async move {
            event.for_each_entry(|entry| {
                if entry.state() == EntityState::Deleted && entry.has_column("deleted_at") {
                    entry.set_state(EntityState::Modified)?;
                    entry.set("deleted_at", 1_700_000_000_i64)?;
                }
                Ok(())
            })
        })
    }
}

#[derive(Debug, FromRow)]
struct CustomerTotal {
    customer: String,
    orders: i64,
    revenue: i64,
}

fn order(id: i64, customer: &str, status: &str, total_cents: i64) -> Order {
    Order {
        id,
        customer: customer.to_string(),
        status: status.to_string(),
        total_cents,
        version: 1,
        deleted_at: None,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut services = ServiceCollection::new();
    services.add_db_context::<ShopDb>(|options| {
        options.connection_string = "sqlite::memory:".to_string();
        options.add_interceptor(SoftDelete);
    });
    let provider = services.build();
    let scope = provider.create_scope();
    let db = scope.get::<ShopDb>().expect("ShopDb is registered");

    db.core()
        .execute_raw(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer TEXT NOT NULL, \
             status TEXT NOT NULL, total_cents INTEGER NOT NULL, version INTEGER NOT NULL, \
             deleted_at INTEGER)",
        )
        .await?;
    db.orders
        .upsert_many(&[
            order(1, "alice", "paid", 1500),
            order(2, "alice", "paid", 500),
            order(3, "bob", "new", 2500),
            order(4, "bob", "paid", 3000),
        ])
        .await?;

    // where / orderby / select
    let paid: Vec<(i64, i64)> = db
        .orders
        .query()
        .filter(Order::STATUS.eq("paid").and(Order::TOTAL_CENTS.ge(1000)))
        .order_by_desc(Order::TOTAL_CENTS)
        .select((Order::ID, Order::TOTAL_CENTS))
        .to_list()
        .await?;
    println!("paid orders over $10: {paid:?}");

    // group by with aggregates into a DTO
    let totals: Vec<CustomerTotal> = db
        .orders
        .query()
        .group_by(Order::CUSTOMER)
        .select((Order::CUSTOMER, count::<Order>(), Order::TOTAL_CENTS.sum()))
        .order_by(Order::CUSTOMER)
        .to_list()
        .await?;
    for total in &totals {
        println!(
            "{}: {} order(s), {} cents",
            total.customer, total.orders, total.revenue
        );
    }

    // Tracked edit: only `status` is written, and `version` guards against lost updates.
    let mut first = db.orders.find(3).await?.expect("order 3 exists");
    first.status = "paid".to_string();
    db.orders.update(&first);
    db.core().save_changes().await?;

    // Set-based update without loading entities.
    let archived = db
        .orders
        .query()
        .filter(Order::TOTAL_CENTS.lt(1000))
        .execute_update(|s| {
            s.set(Order::STATUS, "archived");
        })
        .await?;
    println!("archived {archived} small order(s)");

    // `remove` becomes a soft delete through the interceptor; the filter hides the row.
    let gone = db.orders.find(2).await?.expect("order 2 exists");
    db.orders.remove(&gone);
    db.core().save_changes().await?;
    println!(
        "visible: {}, including deleted: {}",
        db.orders.count().await?,
        db.orders.query().ignore_query_filters().count().await?
    );

    // Stream rows as they arrive (EF Core AsAsyncEnumerable).
    let mut rows = db
        .orders
        .query()
        .as_no_tracking()
        .order_by(Order::ID)
        .stream();
    while let Some(row) = rows.next().await {
        let row = row?;
        println!(
            "#{} {} {} {}",
            row.id, row.customer, row.status, row.total_cents
        );
    }
    Ok(())
}

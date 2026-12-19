use rustnx::web::StatusCode;
use rustnx::data::{DataServiceCollectionExt, DbSet, Entity, ModelBuilder, OnModelCreating};
use rustnx::web::{FromServices, Results, WebApplication};
use serde::Serialize;

#[derive(Debug, Clone, Serialize, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer: String,
    total_cents: i64,
    deleted_at: Option<i64>,
}

#[derive(rustnx::data::DbContext)]
struct ShopDb {
    orders: DbSet<Order>,
}

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        // Soft-deleted orders are hidden unless a query calls `.ignore_query_filters()`.
        model.has_query_filter::<Order>(|_| Ok(Order::DELETED_AT.is_null()));
    }
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder.services().add_db_context::<ShopDb>(|options| {
        options.connection_string = "sqlite::memory:".to_string();
    });

    let mut app = builder.build();

    app.map_post("/orders", |FromServices(db): FromServices<ShopDb>| async move {
        db.core()
            .execute_raw(
                "CREATE TABLE IF NOT EXISTS orders (
                    id INTEGER PRIMARY KEY,
                    customer TEXT NOT NULL,
                    total_cents INTEGER NOT NULL,
                    deleted_at INTEGER
                )",
            )
            .await
            .unwrap();

        let order = Order {
            id: 1,
            customer: "Alice".to_string(),
            total_cents: 1500,
            deleted_at: None,
        };
        db.orders.add(&order);
        db.core().save_changes().await.unwrap();

        Results::created("/orders/1", &order)
    })?;

    app.map_get("/orders", |FromServices(db): FromServices<ShopDb>| async move {
        let orders: Vec<(i64, String)> = db
            .orders
            .query()
            .filter(Order::TOTAL_CENTS.ge(1000))
            .order_by_desc(Order::TOTAL_CENTS)
            .select((Order::ID, Order::CUSTOMER))
            .to_list()
            .await
            .unwrap();
        Results::json(StatusCode::OK, &orders)
    })?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}

use http::StatusCode;
use rustnx::data::{
    DataServiceCollectionExt, DbContext, Entity, Result as DataResult, Row,
};
use rustnx::web::{FromServices, Results, WebApplication};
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

    fn from_row(row: &sqlx::any::AnyRow) -> DataResult<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            customer: row.try_get("customer")?,
            total_cents: row.try_get("total_cents")?,
        })
    }
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_db_context(|options| options.connection_string = "sqlite::memory:".to_string());

    let mut app = builder.build();

    app.map_post("/orders", |FromServices(db): FromServices<DbContext>| async move {
        db.execute_raw(
            "CREATE TABLE IF NOT EXISTS orders (
                id INTEGER PRIMARY KEY,
                customer TEXT NOT NULL,
                total_cents INTEGER NOT NULL
            )",
        )
        .await
        .unwrap();

        let order = Order {
            id: 1,
            customer: "Alice".to_string(),
            total_cents: 1500,
        };
        db.set::<Order>().add(&order);
        db.save_changes().await.unwrap();

        Results::created("/orders/1", &order)
    })?;

    app.map_get("/orders", |FromServices(db): FromServices<DbContext>| async move {
        let orders = db.set::<Order>().to_list().await.unwrap();
        Results::json(StatusCode::OK, &orders)
    })?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}

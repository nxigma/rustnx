//! Relations on in-memory SQLite: configuration, `include` / `include_with`, and navigation
//! expressions in filters, ordering, and projections.
//!
//! Run with `cargo run -p rustnx-data --example relations`.

use rustnx_data::{
    DataServiceCollectionExt, DbSet, Entity, EntityTypeBuilder, EntityTypeConfiguration,
    ModelBuilder, OnModelCreating, Result,
};
use rustnx_hosting::ServiceCollection;

#[derive(Debug, Clone, Entity)]
#[entity(table = "customers")]
struct Customer {
    #[key]
    id: i64,
    name: String,
    deleted_at: Option<i64>,
    #[navigation]
    orders: Vec<Order>,
}

#[derive(Debug, Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer_id: i64,
    total_cents: i64,
    #[navigation]
    customer: Option<Customer>,
    #[navigation]
    items: Vec<OrderItem>,
}

#[derive(Debug, Clone, Entity)]
#[entity(table = "order_items")]
struct OrderItem {
    #[key]
    id: i64,
    order_id: i64,
    line_no: i64,
    product_sku: String,
    quantity: i64,
    #[navigation]
    product: Option<Product>,
}

#[derive(Debug, Clone, Entity)]
#[entity(table = "products")]
struct Product {
    #[key]
    id: i64,
    sku: String,
    name: String,
}

impl EntityTypeConfiguration for Order {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder
            .has_one(Order::CUSTOMER)
            .with_many(Customer::ORDERS)
            .has_foreign_key(Order::CUSTOMER_ID);
        builder
            .has_many(Order::ITEMS)
            .has_foreign_key(OrderItem::ORDER_ID);
    }
}

impl EntityTypeConfiguration for OrderItem {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        // The foreign key references the product's SKU, an alternate key.
        builder
            .has_one(OrderItem::PRODUCT)
            .has_foreign_key(OrderItem::PRODUCT_SKU)
            .has_principal_key(Product::SKU);
    }
}

#[derive(rustnx_data::DbContext)]
struct ShopDb {
    customers: DbSet<Customer>,
    orders: DbSet<Order>,
    order_items: DbSet<OrderItem>,
    products: DbSet<Product>,
}

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        // Soft delete: also hides deleted customers from includes and navigation subqueries.
        model.has_query_filter::<Customer>(|_| Ok(Customer::DELETED_AT.is_null()));
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut services = ServiceCollection::new();
    services.add_db_context::<ShopDb>(|options| {
        options.connection_string = "sqlite::memory:".to_string();
    });
    let provider = services.build();
    let scope = provider.create_scope();
    let db = scope.get::<ShopDb>().expect("ShopDb is registered");

    for sql in [
        "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, deleted_at INTEGER)",
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL, total_cents INTEGER NOT NULL)",
        "CREATE TABLE order_items (id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL, line_no INTEGER NOT NULL, product_sku TEXT NOT NULL, quantity INTEGER NOT NULL)",
        "CREATE TABLE products (id INTEGER PRIMARY KEY, sku TEXT NOT NULL, name TEXT NOT NULL)",
    ] {
        db.core().execute_raw(sql).await?;
    }
    seed(&db).await?;

    // Include: one query per navigation (split query), nested through include_with.
    let orders = db
        .orders
        .query()
        .include(Order::CUSTOMER)
        .include_with(Order::ITEMS, |items| {
            items
                .filter(OrderItem::QUANTITY.gt(0))
                .order_by(OrderItem::LINE_NO)
                .include(OrderItem::PRODUCT)
        })
        .order_by(Order::ID)
        .as_no_tracking()
        .to_list()
        .await?;
    for order in &orders {
        let customer = order
            .customer
            .as_ref()
            .map_or("(deleted)", |c| c.name.as_str());
        let lines: Vec<String> = order
            .items
            .iter()
            .map(|item| {
                let product = item.product.as_ref().map_or("?", |p| p.name.as_str());
                format!("{} x {product}", item.quantity)
            })
            .collect();
        println!("order {} for {customer}: {}", order.id, lines.join(", "));
    }

    // Navigations in filters: customers with an order over 50.00 that contains a mug.
    let mug_buyers = db
        .customers
        .query()
        .filter(
            Customer::ORDERS.any_where(
                Order::TOTAL_CENTS
                    .gt(5_000)
                    .and(Order::ITEMS.any_where(OrderItem::PRODUCT_SKU.eq("MUG"))),
            ),
        )
        .select(Customer::NAME)
        .to_list::<String>()
        .await?;
    println!("big mug buyers: {mug_buyers:?}");

    // Ordering and projection by aggregates over a collection.
    let ranking = db
        .customers
        .query()
        .order_by_desc(Customer::ORDERS.sum(Order::TOTAL_CENTS))
        .select((
            Customer::NAME,
            Customer::ORDERS.count(),
            Customer::ORDERS.sum(Order::TOTAL_CENTS),
        ))
        .to_list::<(String, i64, i64)>()
        .await?;
    println!("customers by revenue: {ranking:?}");

    // A reference value; NULL when the customer is soft-deleted.
    let orphaned = db
        .orders
        .query()
        .filter(Order::CUSTOMER.then(Customer::NAME).is_null())
        .select(Order::ID)
        .to_list::<i64>()
        .await?;
    println!("orders of deleted customers: {orphaned:?}");
    Ok(())
}

async fn seed(db: &ShopDb) -> Result<()> {
    db.customers
        .upsert_many(&[
            customer(1, "alice", None),
            customer(2, "bob", None),
            customer(3, "carol", Some(1)),
        ])
        .await?;
    db.orders
        .upsert_many(&[
            order(10, 1, 7_500),
            order(11, 1, 1_200),
            order(12, 2, 3_000),
            order(13, 3, 9_900),
        ])
        .await?;
    db.order_items
        .upsert_many(&[
            item(1, 10, 1, "MUG", 2),
            item(2, 10, 2, "TEA", 1),
            item(3, 11, 1, "TEA", 0),
            item(4, 12, 1, "MUG", 1),
            item(5, 13, 1, "MUG", 3),
        ])
        .await?;
    db.products
        .insert_ignore_many(&[product(1, "MUG", "Mug"), product(2, "TEA", "Green tea")])
        .await?;
    Ok(())
}

fn customer(id: i64, name: &str, deleted_at: Option<i64>) -> Customer {
    Customer {
        id,
        name: name.to_string(),
        deleted_at,
        orders: Vec::new(),
    }
}

fn order(id: i64, customer_id: i64, total_cents: i64) -> Order {
    Order {
        id,
        customer_id,
        total_cents,
        customer: None,
        items: Vec::new(),
    }
}

fn item(id: i64, order_id: i64, line_no: i64, sku: &str, quantity: i64) -> OrderItem {
    OrderItem {
        id,
        order_id,
        line_no,
        product_sku: sku.to_string(),
        quantity,
        product: None,
    }
}

fn product(id: i64, sku: &str, name: &str) -> Product {
    Product {
        id,
        sku: sku.to_string(),
        name: name.to_string(),
    }
}

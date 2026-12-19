#![cfg(feature = "sqlite")]

use futures_util::StreamExt;
use rustnx_data::{
    Column, DataError, DbContext, DbContextOptions, DbPool, DbQuery, Entity, FromRow, count,
};

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer_id: i64,
    status: String,
    total: i64,
    note: Option<String>,
}

#[derive(Debug, PartialEq, FromRow)]
struct OrderSummary {
    id: i64,
    status: String,
}

#[derive(Debug, PartialEq, FromRow)]
struct CustomerRevenue {
    customer_id: i64,
    revenue: i64,
    orders: i64,
}

/// Reusable query fragments are extension traits on `DbQuery` (the C# pattern of extension
/// methods on `IQueryable<T>`).
trait OrderQueries {
    fn paid(self) -> Self;
    fn at_least(self, total: i64) -> Self;
}

impl OrderQueries for DbQuery<Order> {
    fn paid(self) -> Self {
        self.filter(Order::STATUS.eq("paid"))
    }

    fn at_least(self, total: i64) -> Self {
        self.filter(Order::TOTAL.ge(total))
    }
}

fn order(id: i64, customer_id: i64, status: &str, total: i64) -> Order {
    Order {
        id,
        customer_id,
        status: status.to_string(),
        total,
        note: None,
    }
}

async fn seeded_context() -> DbContext {
    let pool = DbPool::connect(&DbContextOptions::new("sqlite::memory:"))
        .await
        .unwrap();
    let db = DbContext::new(pool);
    db.execute_raw(
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL, \
         status TEXT NOT NULL, total INTEGER NOT NULL, note TEXT)",
    )
    .await
    .unwrap();
    let orders = db.set::<Order>();
    for item in [
        order(1, 10, "paid", 1500),
        order(2, 10, "paid", 500),
        order(3, 20, "new", 2500),
        order(4, 20, "paid", 3000),
        order(5, 30, "paid", 1000),
    ] {
        orders.add(&item);
    }
    let mut noted = order(6, 30, "cancelled", 700);
    noted.note = Some("refund".to_string());
    orders.add(&noted);
    db.save_changes().await.unwrap();
    db.clear_tracker();
    db
}

#[tokio::test]
async fn typed_filters_and_ordering() {
    let db = seeded_context().await;

    let ids: Vec<i64> = db
        .set::<Order>()
        .as_no_tracking()
        .filter(
            Order::STATUS
                .eq("paid")
                .and(Order::TOTAL.ge(1000))
                .or(Order::NOTE.is_not_null()),
        )
        .order_by_desc(Order::CUSTOMER_ID)
        .then_by(Order::TOTAL)
        .to_list()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.id)
        .collect();
    assert_eq!(ids, [6, 5, 4, 1]);

    let page = db
        .set::<Order>()
        .query()
        .order_by(Order::ID)
        .skip(1)
        .take(2)
        .to_list()
        .await
        .unwrap();
    assert_eq!(page.iter().map(|o| o.id).collect::<Vec<_>>(), [2, 3]);

    let refunded = db
        .set::<Order>()
        .query()
        .filter(Order::NOTE.eq("refund"))
        .first_or_default()
        .await
        .unwrap();
    assert_eq!(refunded.map(|o| o.id), Some(6));
}

#[tokio::test]
async fn query_fragments_compose_as_extension_traits() {
    let db = seeded_context().await;

    let count = db
        .set::<Order>()
        .query()
        .paid()
        .at_least(1000)
        .count()
        .await;
    assert_eq!(count.unwrap(), 3);
}

#[tokio::test]
async fn projection_into_tuples_scalars_and_dtos() {
    let db = seeded_context().await;

    let tuples: Vec<(i64, String)> = db
        .set::<Order>()
        .query()
        .filter(Order::CUSTOMER_ID.eq(20))
        .select((Order::ID, Order::STATUS))
        .order_by(Order::ID)
        .to_list()
        .await
        .unwrap();
    assert_eq!(tuples, [(3, "new".to_string()), (4, "paid".to_string())]);

    let totals: Vec<i64> = db
        .set::<Order>()
        .query()
        .select(Order::TOTAL)
        .order_by_desc(Order::TOTAL)
        .take(2)
        .to_list()
        .await
        .unwrap();
    assert_eq!(totals, [3000, 2500]);

    let notes: Vec<Option<String>> = db
        .set::<Order>()
        .query()
        .filter(Order::CUSTOMER_ID.eq(30))
        .select(Order::NOTE)
        .order_by(Order::ID)
        .to_list()
        .await
        .unwrap();
    assert_eq!(notes, [None, Some("refund".to_string())]);

    let summary: Option<OrderSummary> = db
        .set::<Order>()
        .query()
        .select((Order::ID, Order::STATUS))
        .order_by_desc(Order::ID)
        .first_or_default()
        .await
        .unwrap();
    assert_eq!(
        summary,
        Some(OrderSummary {
            id: 6,
            status: "cancelled".to_string()
        })
    );

    // Projections do not attach anything to the change tracker.
    assert_eq!(db.tracked_count(), 0);
}

#[tokio::test]
async fn group_by_with_aggregates_and_having() {
    let db = seeded_context().await;

    let revenue: Vec<CustomerRevenue> = db
        .set::<Order>()
        .query()
        .filter(Order::STATUS.eq("paid"))
        .group_by(Order::CUSTOMER_ID)
        .having(count::<Order>().ge(2).or(Order::TOTAL.sum().ge(3000)))
        .select((Order::CUSTOMER_ID, Order::TOTAL.sum(), count::<Order>()))
        .order_by(Order::CUSTOMER_ID)
        .to_list()
        .await
        .unwrap();
    assert_eq!(
        revenue,
        [
            CustomerRevenue {
                customer_id: 10,
                revenue: 2000,
                orders: 2
            },
            CustomerRevenue {
                customer_id: 20,
                revenue: 3000,
                orders: 1
            },
        ]
    );

    let (min, max, avg, ids): (i64, i64, f64, i64) = db
        .set::<Order>()
        .query()
        .filter(Order::STATUS.eq("paid"))
        .select((
            Order::TOTAL.min(),
            Order::TOTAL.max(),
            Order::TOTAL.avg(),
            Order::ID.count(),
        ))
        .first_or_default()
        .await
        .unwrap()
        .unwrap();
    assert_eq!((min, max, ids), (500, 3000, 4));
    assert!((avg - 1500.0).abs() < f64::EPSILON);
}

#[tokio::test]
async fn generated_sql_matches_snapshots() {
    let db = seeded_context().await;

    let query = db
        .set::<Order>()
        .query()
        .filter(Order::STATUS.eq("paid").and(Order::TOTAL.ge(1000)))
        .order_by_desc(Order::ID)
        .then_by(Order::CUSTOMER_ID)
        .skip(20)
        .take(10);
    assert_eq!(
        query.to_query_string().unwrap(),
        r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "status" = ? AND "total" >= ? ORDER BY "id" DESC, "customer_id" ASC LIMIT ? OFFSET ?"#
    );

    let grouped = db
        .set::<Order>()
        .query()
        .filter(Order::NOTE.is_null())
        .group_by(Order::CUSTOMER_ID)
        .having(count::<Order>().gt(1))
        .select((Order::CUSTOMER_ID, Order::TOTAL.sum(), count::<Order>()));
    assert_eq!(
        grouped.to_query_string().unwrap(),
        r#"SELECT "customer_id", SUM("total"), COUNT(*) FROM "orders" WHERE "note" IS NULL GROUP BY "customer_id" HAVING COUNT(*) > ?"#
    );

    let search = db
        .set::<Order>()
        .query()
        .filter(Order::STATUS.ends_with("_%"));
    assert_eq!(
        search.to_query_string().unwrap(),
        r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "status" LIKE ? ESCAPE '\'"#
    );
}

#[tokio::test]
async fn streams_entities_and_projections() {
    let db = seeded_context().await;

    let mut stream = Box::pin(
        db.set::<Order>()
            .query()
            .filter(Order::STATUS.eq("paid"))
            .order_by(Order::ID)
            .stream(),
    );
    let mut ids = Vec::new();
    while let Some(order) = stream.next().await {
        ids.push(order.unwrap().id);
    }
    assert_eq!(ids, [1, 2, 4, 5]);
    // Tracked streams attach entities as they are yielded.
    assert_eq!(db.tracked_count(), 4);

    let statuses: Vec<String> = db
        .set::<Order>()
        .query()
        .select(Order::STATUS)
        .order_by(Order::ID)
        .stream::<String>()
        .map(Result::unwrap)
        .collect()
        .await;
    assert_eq!(statuses.len(), 6);
    assert_eq!(statuses[2], "new");
}

#[tokio::test]
async fn dropping_a_stream_early_releases_the_connection() {
    // A single-connection pool: a stream that kept its connection would block the next query.
    let db = seeded_context().await;

    let first = Box::pin(
        db.set::<Order>()
            .as_no_tracking()
            .order_by(Order::ID)
            .stream(),
    )
    .next()
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first.id, 1);

    let total = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        db.set::<Order>().query().count(),
    )
    .await
    .expect("the dropped stream released its connection")
    .unwrap();
    assert_eq!(total, 6);
}

#[tokio::test]
async fn streams_read_inside_an_explicit_transaction() {
    let db = seeded_context().await;
    let tx = db.begin_transaction().await.unwrap();
    db.execute_raw("INSERT INTO orders VALUES (7, 40, 'new', 10, NULL)")
        .await
        .unwrap();

    let ids: Vec<i64> = db
        .set::<Order>()
        .as_no_tracking()
        .filter(Order::CUSTOMER_ID.eq(40))
        .stream()
        .map(|order| order.unwrap().id)
        .collect()
        .await;
    assert_eq!(ids, [7]);

    tx.rollback().await.unwrap();
    assert_eq!(db.set::<Order>().query().count().await.unwrap(), 6);
}

#[tokio::test]
async fn invalid_columns_fail_every_terminal_operation() {
    let db = seeded_context().await;
    let unmapped = Column::<Order, String>::new("password_hash");

    let streamed: Vec<_> = db
        .set::<Order>()
        .query()
        .order_by(unmapped)
        .stream()
        .collect()
        .await;
    assert!(matches!(
        streamed.as_slice(),
        [Err(DataError::InvalidEntity(_))]
    ));

    let projected = db
        .set::<Order>()
        .query()
        .group_by(unmapped)
        .select(Order::ID)
        .to_list::<i64>()
        .await;
    assert!(matches!(projected, Err(DataError::InvalidEntity(_))));
}

mod common;

use std::sync::Arc;

use common::TestDb;
use futures_util::StreamExt;
use rustnx_data::{
    Column, ColumnExpr, DataError, DbBackend, DbContext, DbQuery, Entity, FromRow, case, count, row,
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

async fn seeded_context(test_db: Arc<TestDb>) -> DbContext {
    let db = test_db.context().await;
    db.execute_raw(
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer_id BIGINT NOT NULL, \
         status VARCHAR(64) NOT NULL, total BIGINT NOT NULL, note VARCHAR(255))",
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
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;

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
    })
    .await;
}

#[tokio::test]
async fn query_fragments_compose_as_extension_traits() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;

        let count = db
            .set::<Order>()
            .query()
            .paid()
            .at_least(1000)
            .count()
            .await;
        assert_eq!(count.unwrap(), 3);
    })
    .await;
}

#[tokio::test]
async fn projection_into_tuples_scalars_and_dtos() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;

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
    })
    .await;
}

#[tokio::test]
async fn group_by_with_aggregates_and_having() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;

        let counts: Vec<(i64, i64)> = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.eq("paid"))
            .group_by(Order::CUSTOMER_ID)
            .having(count::<Order>().ge(2))
            .select((Order::CUSTOMER_ID, count::<Order>()))
            .order_by(Order::CUSTOMER_ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(counts, [(10, 2)]);

        let (min, max, ids): (i64, i64, i64) = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.eq("paid"))
            .select((Order::TOTAL.min(), Order::TOTAL.max(), Order::ID.count()))
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        assert_eq!((min, max, ids), (500, 3000, 4));

        // `SUM` on an integer column is cast back to its type, so it decodes on every backend.
        {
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

            let avg: f64 = db
                .set::<Order>()
                .query()
                .filter(Order::STATUS.eq("paid"))
                .select(Order::TOTAL.avg())
                .first_or_default()
                .await
                .unwrap()
                .unwrap();
            assert!((avg - 1500.0).abs() < f64::EPSILON);
        }
    })
    .await;
}

#[tokio::test]
async fn case_in_select_having_ordering_and_filter() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
        let orders = db.set::<Order>();

        // Over aggregates: customer totals are 2000, 5500, and 1700.
        let tier = case()
            .when(Order::TOTAL.sum().ge(5000), 2_i64)
            .when(count::<Order>().ge(2).and(Order::TOTAL.sum().ge(1800)), 1)
            .otherwise(0);
        let query = orders
            .query()
            .group_by(Order::CUSTOMER_ID)
            .having(tier.clone().lt(2))
            .select((Order::CUSTOMER_ID, tier.clone()))
            .order_by(tier);
        let sql = query.to_query_string().unwrap();
        let expected = match db.pool().backend() {
            DbBackend::Sqlite => {
                r#"(CASE WHEN (SUM("total") >= ?) THEN ? WHEN (COUNT(*) >= ? AND SUM("total") >= ?) THEN ? ELSE ? END)"#
            }
            DbBackend::Postgres => {
                r#"(CASE WHEN (CAST(SUM("total") AS BIGINT) >= $1) THEN $2 WHEN (COUNT(*) >= $3 AND CAST(SUM("total") AS BIGINT) >= $4) THEN $5 ELSE $6 END)"#
            }
            DbBackend::Mysql => {
                "(CASE WHEN (CAST(SUM(`total`) AS SIGNED) >= ?) THEN ? WHEN (COUNT(*) >= ? AND CAST(SUM(`total`) AS SIGNED) >= ?) THEN ? ELSE ? END)"
            }
            other => unreachable!("unexpected backend {other:?}"),
        };
        assert!(sql.contains(expected), "{sql}");
        let tiers: Vec<(i64, i64)> = query.to_list().await.unwrap();
        assert_eq!(tiers, [(30, 0), (10, 1)]);

        // Over columns, with text and nullable results.
        let size = case()
            .when(Order::TOTAL.ge(2500), "large".to_string())
            .otherwise("small".to_string());
        let flag = case().when(Order::NOTE.is_not_null(), Some(1)).otherwise(None);
        let rows: Vec<(i64, String, Option<i32>)> = orders
            .query()
            .filter(Order::ID.ge(4))
            .select((Order::ID, size.clone(), flag))
            .order_by(Order::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(
            rows,
            [
                (4, "large".to_string(), None),
                (5, "small".to_string(), None),
                (6, "small".to_string(), Some(1)),
            ]
        );
        let large = orders.query().filter(size.eq("large")).count().await;
        assert_eq!(large.unwrap(), 2);
    })
    .await;
}

#[tokio::test]
async fn aggregates_compare_with_each_other() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
        let (min, max) = (|| Order::TOTAL.min(), || Order::TOTAL.max());
        let note = || Order::NOTE.min();
        for (having, expected) in [
            (min().eq_expr(max()), vec![]),
            (min().ne_expr(max()), vec![10, 20, 30]),
            (min().lt_expr(max()), vec![10, 20, 30]),
            (min().le_expr(max()), vec![10, 20, 30]),
            (min().gt_expr(max()), vec![]),
            (min().ge_expr(max()), vec![]),
            (Order::TOTAL.sum().gt_expr(max()), vec![10, 20, 30]),
            // `Option<String>` with `String`; a NULL note does not match.
            (note().lt_expr(Order::STATUS.max()), vec![]),
            (note().gt_expr(Order::STATUS.min()), vec![30]),
        ] {
            let customers: Vec<i64> = db
                .set::<Order>()
                .query()
                .group_by(Order::CUSTOMER_ID)
                .having(having)
                .select(Order::CUSTOMER_ID)
                .order_by(Order::CUSTOMER_ID)
                .to_list()
                .await
                .unwrap();
            assert_eq!(customers, expected);
        }
    })
    .await;
}

#[tokio::test]
async fn count_distinct_in_select_having_and_ordering() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
        let orders = db.set::<Order>();

        let total = orders.query().select(Order::CUSTOMER_ID.count_distinct());
        let expected = match db.pool().backend() {
            DbBackend::Mysql => "SELECT COUNT(DISTINCT `customer_id`) FROM `orders`",
            _ => r#"SELECT COUNT(DISTINCT "customer_id") FROM "orders""#,
        };
        assert_eq!(total.to_query_string().unwrap(), expected);
        assert_eq!(total.first_or_default::<i64>().await.unwrap(), Some(3));

        // NULL is not counted: only one order has a note.
        let notes = orders.query().select(Order::NOTE.count_distinct());
        assert_eq!(notes.first_or_default::<i64>().await.unwrap(), Some(1));

        // Customer 10 has two orders with the same status.
        let grouped: Vec<(i64, i64)> = orders
            .query()
            .group_by(Order::CUSTOMER_ID)
            .select((Order::CUSTOMER_ID, Order::STATUS.count_distinct()))
            .order_by(Order::STATUS.count_distinct())
            .then_by(Order::CUSTOMER_ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(grouped, [(10, 1), (20, 2), (30, 2)]);
        let mixed: Vec<i64> = orders
            .query()
            .group_by(Order::CUSTOMER_ID)
            .having(Order::STATUS.count_distinct().gt(1))
            .select(Order::CUSTOMER_ID)
            .order_by(Order::CUSTOMER_ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(mixed, [20, 30]);
    })
    .await;
}

#[tokio::test]
async fn generated_sql_matches_snapshots() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;

        let query = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.eq("paid").and(Order::TOTAL.ge(1000)))
            .order_by_desc(Order::ID)
            .then_by(Order::CUSTOMER_ID)
            .skip(20)
            .take(10);
        let expected_query = match db.pool().backend() {
            DbBackend::Sqlite => {
                r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "status" = ? AND "total" >= ? ORDER BY "id" DESC, "customer_id" ASC LIMIT ? OFFSET ?"#
            }
            DbBackend::Postgres => {
                r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "status" = $1 AND "total" >= $2 ORDER BY "id" DESC, "customer_id" ASC LIMIT $3 OFFSET $4"#
            }
            DbBackend::Mysql => {
                "SELECT `id`, `customer_id`, `status`, `total`, `note` FROM `orders` WHERE `status` = ? AND `total` >= ? ORDER BY `id` DESC, `customer_id` ASC LIMIT ? OFFSET ?"
            }
            other => unreachable!("unexpected backend {other:?}"),
        };
        assert_eq!(query.to_query_string().unwrap(), expected_query);

        let grouped = db
            .set::<Order>()
            .query()
            .filter(Order::NOTE.is_null())
            .group_by(Order::CUSTOMER_ID)
            .having(count::<Order>().gt(1))
            .select((Order::CUSTOMER_ID, Order::TOTAL.sum(), count::<Order>()));
        let expected_grouped = match db.pool().backend() {
            DbBackend::Sqlite => {
                r#"SELECT "customer_id", SUM("total"), COUNT(*) FROM "orders" WHERE "note" IS NULL GROUP BY "customer_id" HAVING COUNT(*) > ?"#
            }
            DbBackend::Postgres => {
                r#"SELECT "customer_id", CAST(SUM("total") AS BIGINT), COUNT(*) FROM "orders" WHERE "note" IS NULL GROUP BY "customer_id" HAVING COUNT(*) > $1"#
            }
            DbBackend::Mysql => {
                "SELECT `customer_id`, CAST(SUM(`total`) AS SIGNED), COUNT(*) FROM `orders` WHERE `note` IS NULL GROUP BY `customer_id` HAVING COUNT(*) > ?"
            }
            other => unreachable!("unexpected backend {other:?}"),
        };
        assert_eq!(grouped.to_query_string().unwrap(), expected_grouped);

        let search = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.ends_with("_%"));
        let expected_search = match db.pool().backend() {
            DbBackend::Sqlite => {
                r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "status" LIKE ? ESCAPE '\'"#
            }
            DbBackend::Postgres => {
                r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "status" LIKE $1 ESCAPE E'\\'"#
            }
            DbBackend::Mysql => {
                r#"SELECT `id`, `customer_id`, `status`, `total`, `note` FROM `orders` WHERE `status` LIKE ? ESCAPE '\\'"#
            }
            other => unreachable!("unexpected backend {other:?}"),
        };
        assert_eq!(search.to_query_string().unwrap(), expected_search);
    })
    .await;
}

#[tokio::test]
async fn streams_entities_and_projections() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;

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
    })
    .await;
}

#[tokio::test]
async fn dropping_a_stream_early_releases_the_connection() {
    common::for_each_backend(|test_db| async move {
        // A single-connection pool: a stream that kept its connection would block the next query.
        let db = seeded_context(test_db).await;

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
    })
    .await;
}

#[tokio::test]
async fn streams_read_inside_an_explicit_transaction() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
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
    })
    .await;
}

#[tokio::test]
async fn invalid_columns_fail_every_terminal_operation() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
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
    })
    .await;
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "flags")]
struct Flag {
    #[key]
    id: i64,
    enabled: bool,
    verified: Option<bool>,
}

#[tokio::test]
async fn bool_columns_round_trip_and_filter_on_all_backends() {
    common::for_each_backend(|test_db| async move {
        let db = test_db.context().await;
        db.execute_raw(
            "CREATE TABLE flags (id BIGINT PRIMARY KEY, enabled BOOLEAN NOT NULL, verified BOOLEAN)",
        )
        .await
        .unwrap();

        let flags = db.set::<Flag>();
        flags.add(&Flag {
            id: 1,
            enabled: true,
            verified: Some(false),
        });
        flags.add(&Flag {
            id: 2,
            enabled: false,
            verified: None,
        });
        db.save_changes().await.unwrap();
        db.clear_tracker();

        let enabled = flags
            .as_no_tracking()
            .filter(Flag::ENABLED.eq(true))
            .order_by(Flag::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(
            enabled,
            [Flag {
                id: 1,
                enabled: true,
                verified: Some(false)
            }]
        );

        let all = flags.as_no_tracking().order_by(Flag::ID).to_list().await.unwrap();
        assert_eq!(all.len(), 2);
        assert!(!all[1].enabled);
        assert_eq!(all[1].verified, None);

        let projected: Vec<(bool, Option<bool>)> = flags
            .query()
            .select((Flag::ENABLED, Flag::VERIFIED))
            .order_by(Flag::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(projected, [(true, Some(false)), (false, None)]);
    })
    .await;
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "primitive_records")]
struct PrimitiveRecord {
    #[key]
    id: i64,
    active: bool,
    small: i16,
    int_val: i32,
    float_val: f32,
    double_val: f64,
    #[column(max_length = 64)]
    label: String,
    payload: Vec<u8>,
    opt_label: Option<String>,
    opt_bytes: Option<Vec<u8>>,
}

#[tokio::test]
async fn all_primitives_and_options_round_trip_on_all_backends() {
    use rustnx_data::ColumnType;

    let meta = PrimitiveRecord::metadata();
    assert_eq!(
        meta.column("active").unwrap().column_type,
        Some(ColumnType::Boolean)
    );
    assert_eq!(
        meta.column("small").unwrap().column_type,
        Some(ColumnType::SmallInt)
    );
    assert_eq!(
        meta.column("int_val").unwrap().column_type,
        Some(ColumnType::Integer)
    );
    assert_eq!(
        meta.column("id").unwrap().column_type,
        Some(ColumnType::BigInt)
    );
    assert_eq!(
        meta.column("float_val").unwrap().column_type,
        Some(ColumnType::Float)
    );
    assert_eq!(
        meta.column("double_val").unwrap().column_type,
        Some(ColumnType::Double)
    );
    assert_eq!(
        meta.column("label").unwrap().column_type,
        Some(ColumnType::String(Some(64)))
    );
    assert_eq!(
        meta.column("payload").unwrap().column_type,
        Some(ColumnType::Bytes)
    );
    assert_eq!(
        meta.column("opt_label").unwrap().column_type,
        Some(ColumnType::String(None))
    );

    common::for_each_backend(|test_db| async move {
        let db = test_db.context().await;
        let create_sql = match db.pool().backend() {
            DbBackend::Sqlite => {
                "CREATE TABLE primitive_records (id BIGINT PRIMARY KEY, active BOOLEAN NOT NULL, small SMALLINT NOT NULL, int_val INTEGER NOT NULL, float_val REAL NOT NULL, double_val REAL NOT NULL, label VARCHAR(64) NOT NULL, payload BLOB NOT NULL, opt_label VARCHAR(64), opt_bytes BLOB)"
            }
            DbBackend::Postgres => {
                "CREATE TABLE primitive_records (id BIGINT PRIMARY KEY, active BOOLEAN NOT NULL, small SMALLINT NOT NULL, int_val INTEGER NOT NULL, float_val REAL NOT NULL, double_val DOUBLE PRECISION NOT NULL, label VARCHAR(64) NOT NULL, payload BYTEA NOT NULL, opt_label VARCHAR(64), opt_bytes BYTEA)"
            }
            DbBackend::Mysql => {
                "CREATE TABLE primitive_records (id BIGINT PRIMARY KEY, active BOOLEAN NOT NULL, small SMALLINT NOT NULL, int_val INT NOT NULL, float_val FLOAT NOT NULL, double_val DOUBLE NOT NULL, label VARCHAR(64) NOT NULL, payload BLOB NOT NULL, opt_label VARCHAR(64), opt_bytes BLOB)"
            }
            other => unreachable!("unexpected backend {other:?}"),
        };
        db.execute_raw(create_sql).await.unwrap();

        let first = PrimitiveRecord {
            id: 1,
            active: true,
            small: -12,
            int_val: 123_456,
            float_val: 1.5,
            double_val: 3.25,
            label: "alpha".to_string(),
            payload: vec![1, 2, 3, 255],
            opt_label: Some("present".to_string()),
            opt_bytes: Some(vec![9, 8]),
        };
        let second = PrimitiveRecord {
            id: 2,
            active: false,
            small: 42,
            int_val: -99,
            float_val: -0.5,
            double_val: 0.125,
            label: "beta".to_string(),
            payload: vec![],
            opt_label: None,
            opt_bytes: None,
        };

        let set = db.set::<PrimitiveRecord>();
        set.add(&first);
        set.add(&second);
        db.save_changes().await.unwrap();
        db.clear_tracker();

        let loaded = set
            .as_no_tracking()
            .order_by(PrimitiveRecord::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(loaded, [first, second]);
    })
    .await;
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "quotes")]
struct Quote {
    #[key]
    id: i64,
    instrument: String,
    day: i64,
    close: i64,
}

fn quote(id: i64, instrument: &str, day: i64, close: i64) -> Quote {
    Quote {
        id,
        instrument: instrument.to_string(),
        day,
        close,
    }
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn ilike_ignores_case_on_postgres_and_is_refused_elsewhere() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
        let orders = db.set::<Order>();
        let query = orders
            .query()
            .filter(Order::STATUS.ilike("PA%").and(Order::TOTAL.ge(1000)))
            .order_by(Order::ID)
            .select(Order::ID);

        if db.pool().backend() != DbBackend::Postgres {
            assert!(matches!(
                query.to_query_string(),
                Err(DataError::UnsupportedBackend {
                    feature: "ilike",
                    ..
                })
            ));
            assert!(matches!(
                query.to_list::<i64>().await,
                Err(DataError::UnsupportedBackend {
                    feature: "ilike",
                    ..
                })
            ));
            return;
        }

        assert_eq!(
            query.to_query_string().unwrap(),
            r#"SELECT "id" FROM "orders" WHERE ("status" ILIKE $1) AND "total" >= $2 ORDER BY "id" ASC"#
        );
        assert_eq!(query.to_list::<i64>().await.unwrap(), [1, 4, 5]);

        // `like` stays case-sensitive, and a backslash escapes a wildcard.
        let count = |filter| orders.query().filter(filter).count();
        assert_eq!(count(Order::STATUS.like("PA%")).await.unwrap(), 0);
        assert_eq!(count(Order::STATUS.ilike(r"PA\%")).await.unwrap(), 0);
        assert_eq!(count(Order::STATUS.ilike("PA%").not()).await.unwrap(), 2);
    })
    .await;
}

/// The keyset pagination patterns of `docs/data.md`: a row value, and the filter written out.
#[tokio::test]
async fn keyset_pagination_visits_every_row_once() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
        let row_value =
            |customer: i64, id: i64| row((Order::CUSTOMER_ID, Order::ID)).lt((customer, id));
        let written_out = |customer: i64, id: i64| {
            Order::CUSTOMER_ID
                .le(customer)
                .and(Order::CUSTOMER_ID.lt(customer).or(Order::ID.lt(id)))
        };
        let filters: [&dyn Fn(i64, i64) -> ColumnExpr<Order>; 2] = [&row_value, &written_out];
        for after in filters {
            let mut last: Option<(i64, i64)> = None;
            let mut pages = Vec::new();
            loop {
                let mut query = db.set::<Order>().query();
                if let Some((customer, id)) = last {
                    query = query.filter(after(customer, id));
                }
                let page: Vec<(i64, i64)> = query
                    .order_by_desc(Order::CUSTOMER_ID)
                    .then_by_desc(Order::ID)
                    .take(3)
                    .select((Order::CUSTOMER_ID, Order::ID))
                    .to_list()
                    .await
                    .unwrap();
                let Some(end) = page.last() else { break };
                last = Some(*end);
                pages.push(page);
            }
            // The first page ends between two rows with the same customer.
            assert_eq!(
                pages,
                [
                    vec![(30, 6), (30, 5), (20, 4)],
                    vec![(20, 3), (10, 2), (10, 1)]
                ]
            );
        }
    })
    .await;
}

#[tokio::test]
async fn row_values_compare_and_combine_with_other_predicates() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(test_db).await;
        let orders = db.set::<Order>();
        let query = orders
            .query()
            .filter(
                Order::TOTAL
                    .ge(600)
                    .and(row((Order::CUSTOMER_ID, Order::STATUS, Order::ID)).gt((20, "new", 3))),
            )
            .order_by(Order::ID)
            .skip(1)
            .take(5);
        let expected = match db.pool().backend() {
            DbBackend::Sqlite => {
                r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "total" >= ? AND ("customer_id", "status", "id") > (?, ?, ?) ORDER BY "id" ASC LIMIT ? OFFSET ?"#
            }
            DbBackend::Postgres => {
                r#"SELECT "id", "customer_id", "status", "total", "note" FROM "orders" WHERE "total" >= $1 AND ("customer_id", "status", "id") > ($2, $3, $4) ORDER BY "id" ASC LIMIT $5 OFFSET $6"#
            }
            DbBackend::Mysql => {
                "SELECT `id`, `customer_id`, `status`, `total`, `note` FROM `orders` WHERE `total` >= ? AND (`customer_id`, `status`, `id`) > (?, ?, ?) ORDER BY `id` ASC LIMIT ? OFFSET ?"
            }
            other => unreachable!("unexpected backend {other:?}"),
        };
        assert_eq!(query.to_query_string().unwrap(), expected);
        let ids: Vec<i64> = query.select(Order::ID).to_list().await.unwrap();
        assert_eq!(ids, [5, 6]);

        let key = || row((Order::CUSTOMER_ID, Order::ID));
        for (filter, expected) in [
            (key().lt((20, 3)), vec![1, 2]),
            (key().le((20, 3)), vec![1, 2, 3]),
            (key().gt((20, 3)), vec![4, 5, 6]),
            (key().ge((20, 3)), vec![3, 4, 5, 6]),
            (key().lt((20, 3)).not(), vec![3, 4, 5, 6]),
            (key().lt((10, 2)).or(Order::ID.eq(6)), vec![1, 6]),
        ] {
            let ids: Vec<i64> = orders
                .query()
                .filter(filter)
                .order_by(Order::ID)
                .select(Order::ID)
                .to_list()
                .await
                .unwrap();
            assert_eq!(ids, expected);
        }
    })
    .await;
}

#[tokio::test]
async fn distinct_on_keeps_the_first_row_per_key_on_postgres() {
    common::for_each_backend(|test_db| async move {
        let db = test_db.context().await;
        db.execute_raw("CREATE TABLE quotes (id BIGINT PRIMARY KEY, instrument VARCHAR(16) NOT NULL, day BIGINT NOT NULL, close BIGINT NOT NULL)")
            .await
            .unwrap();
        db.set::<Quote>()
            .upsert_many(&[
                quote(1, "BTC", 1, 100),
                quote(2, "BTC", 3, 120),
                quote(3, "BTC", 2, 110),
                quote(4, "ETH", 1, 10),
                quote(5, "ETH", 2, 12),
            ])
            .await
            .unwrap();
        let latest = db
            .set::<Quote>()
            .query()
            .as_no_tracking()
            .distinct_on(Quote::INSTRUMENT)
            .order_by_desc(Quote::DAY);

        if db.pool().backend() != DbBackend::Postgres {
            match latest.to_list().await {
                Err(DataError::UnsupportedBackend { feature, .. }) => {
                    assert_eq!(feature, "distinct_on")
                }
                other => panic!("expected UnsupportedBackend, got {other:?}"),
            }
            return;
        }

        // The distinct column is put in front of the ORDER BY.
        assert_eq!(
            latest.to_query_string().unwrap(),
            r#"SELECT DISTINCT ON ("instrument") "id", "instrument", "day", "close" FROM "quotes" ORDER BY "instrument" ASC, "day" DESC"#
        );
        assert_eq!(
            latest.clone().to_list().await.unwrap(),
            [quote(2, "BTC", 3, 120), quote(5, "ETH", 2, 12)]
        );

        // A distinct column already leading the ORDER BY keeps its direction.
        let descending = db
            .set::<Quote>()
            .query()
            .as_no_tracking()
            .distinct_on(Quote::INSTRUMENT)
            .order_by_desc(Quote::INSTRUMENT)
            .then_by(Quote::DAY);
        assert!(
            descending
                .to_query_string()
                .unwrap()
                .ends_with(r#"ORDER BY "instrument" DESC, "day" ASC"#)
        );
        assert_eq!(
            descending.to_list().await.unwrap(),
            [quote(4, "ETH", 1, 10), quote(1, "BTC", 1, 100)]
        );

        // Projections keep DISTINCT ON; count() refuses it.
        let closes: Vec<(String, i64)> = latest
            .clone()
            .select((Quote::INSTRUMENT, Quote::CLOSE))
            .to_list()
            .await
            .unwrap();
        assert_eq!(closes, [("BTC".to_string(), 120), ("ETH".to_string(), 12)]);
        assert!(matches!(
            latest.count().await,
            Err(DataError::InvalidEntity(message)) if message.contains("count()")
        ));
    })
    .await;
}

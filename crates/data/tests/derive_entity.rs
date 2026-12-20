mod common;

use rustnx_data::{
    Column, ColumnMetadata, DataError, DbContext, DbPool, Entity, EntityState, RelationKind, Result,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct OrderItem {
    id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    #[column(max_length = 32)]
    status: String,
    #[column(name = "total_cents", precision = 18, scale = 2)]
    total: i64,
    #[concurrency_token]
    version: i32,
    customer_id: Option<i64>,
    #[column(skip)]
    cached_note: String,
    #[navigation]
    items: Vec<OrderItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "order_lines")]
struct OrderLine {
    #[key]
    order_id: i64,
    #[key]
    line_no: i32,
    quantity: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManualEntity {
    id: i64,
    label: String,
}

impl Entity for ManualEntity {
    type Key = i64;
    const TABLE_NAME: &'static str = "manual_entities";
    const KEY_COLUMN: &'static str = "id";

    fn key(&self) -> Self::Key {
        self.id
    }

    fn key_value(key: &Self::Key) -> sea_query::Value {
        (*key).into()
    }

    fn columns() -> &'static [&'static str] {
        &["id", "label"]
    }

    fn to_values(&self) -> Vec<sea_query::Value> {
        vec![self.id.into(), self.label.clone().into()]
    }

    fn from_row(row: &rustnx_data::DbRow) -> Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            label: row.try_get("label")?,
        })
    }
}

fn assert_column<E: Entity, T: rustnx_data::DbValue>(column: Column<E, T>, expected_name: &str) {
    assert_eq!(column.name(), expected_name);
}

#[test]
fn derived_entity_generates_columns_metadata_keys_and_relations() {
    assert_eq!(Order::TABLE_NAME, "orders");
    assert_eq!(Order::KEY_COLUMN, "id");
    assert_eq!(
        Order::columns(),
        &["id", "status", "total_cents", "version", "customer_id"]
    );
    assert_eq!(Order::key_columns(), vec!["id"]);

    assert_column(Order::ID, "id");
    assert_column(Order::STATUS, "status");
    assert_column(Order::TOTAL, "total_cents");
    assert_column(Order::VERSION, "version");
    assert_column(Order::CUSTOMER_ID, "customer_id");

    let metadata = Order::metadata();
    assert_eq!(metadata.table, "orders");
    assert_eq!(metadata.key.columns, vec!["id"]);
    assert!(metadata.indexes.is_empty());

    let names: Vec<&str> = metadata.columns.iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        vec!["id", "status", "total_cents", "version", "customer_id"]
    );

    let status = metadata.column("status").unwrap();
    assert_eq!(status.max_length, Some(32));
    assert!(!status.nullable);
    assert!(!status.concurrency_token);
    assert_eq!(status.type_name, std::any::type_name::<String>());

    let total = metadata.column("total_cents").unwrap();
    assert_eq!(total.precision, Some(18));
    assert_eq!(total.scale, Some(2));
    assert_eq!(total.type_name, std::any::type_name::<i64>());

    let version = metadata.column("version").unwrap();
    assert!(version.concurrency_token);

    let customer = metadata.column("customer_id").unwrap();
    assert!(customer.nullable);
    assert_eq!(customer.type_name, std::any::type_name::<i64>());

    assert_eq!(metadata.relations.len(), 1);
    let relation = &metadata.relations[0];
    assert_eq!(relation.name, "items");
    assert_eq!(relation.target, std::any::type_name::<OrderItem>());
    assert_eq!(relation.kind, RelationKind::HasMany);
    assert_eq!(relation.foreign_key, None);
    assert_eq!(relation.inverse, None);
    assert_eq!(relation.delete_behavior, None);

    let order = Order {
        id: 7,
        status: "new".to_string(),
        total: 1500,
        version: 3,
        customer_id: Some(42),
        cached_note: "ignored".to_string(),
        items: Vec::new(),
    };
    assert_eq!(order.key(), 7);
    assert_eq!(
        order.to_values(),
        vec![
            sea_query::Value::from(7_i64),
            sea_query::Value::from("new"),
            sea_query::Value::from(1500_i64),
            sea_query::Value::from(3_i32),
            sea_query::Value::from(Some(42_i64)),
        ]
    );
}

#[test]
fn composite_key_derive_generates_tuple_key_and_multiple_key_columns() {
    assert_eq!(OrderLine::key_columns(), vec!["order_id", "line_no"]);
    assert_eq!(
        OrderLine::metadata().key.columns,
        vec!["order_id", "line_no"]
    );
    assert_column(OrderLine::ORDER_ID, "order_id");
    assert_column(OrderLine::LINE_NO, "line_no");
    assert_column(OrderLine::QUANTITY, "quantity");

    let line = OrderLine {
        order_id: 10,
        line_no: 2,
        quantity: 5,
    };
    assert_eq!(line.key(), (10, 2));
    assert_eq!(
        OrderLine::key_values(&line.key()),
        vec![
            sea_query::Value::from(10_i64),
            sea_query::Value::from(2_i32),
        ]
    );
}

#[test]
fn hand_written_entity_keeps_compiling_with_default_metadata_and_keys() {
    let metadata = ManualEntity::metadata();
    assert_eq!(metadata.table, "manual_entities");
    assert_eq!(metadata.key.columns, vec!["id"]);
    assert_eq!(metadata.columns.len(), 2);
    assert_eq!(metadata.columns[0], ColumnMetadata::new("id", ""));
    assert!(metadata.columns[0].max_length.is_none());
    assert!(metadata.indexes.is_empty());
    assert!(metadata.relations.is_empty());

    assert_eq!(ManualEntity::key_columns(), vec!["id"]);
    assert_eq!(
        ManualEntity::key_values(&9),
        vec![sea_query::Value::from(9_i64)]
    );
}

async fn create_orders_table(pool: &DbPool) {
    pool.execute_raw(
        "CREATE TABLE orders (\
            id BIGINT PRIMARY KEY, \
            status VARCHAR(64) NOT NULL, \
            total_cents BIGINT NOT NULL, \
            version INT NOT NULL, \
            customer_id BIGINT\
        )",
    )
    .await
    .unwrap();
}

async fn create_order_lines_table(pool: &DbPool) {
    pool.execute_raw(
        "CREATE TABLE order_lines (\
            order_id BIGINT NOT NULL, \
            line_no INT NOT NULL, \
            quantity BIGINT NOT NULL, \
            PRIMARY KEY (order_id, line_no)\
        )",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn derived_entity_round_trips_and_typed_columns_filter_queries() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        create_orders_table(&pool).await;
        let db = DbContext::new(pool);

        let first = Order {
            id: 1,
            status: "new".to_string(),
            total: 1500,
            version: 1,
            customer_id: None,
            cached_note: "not stored".to_string(),
            items: Vec::new(),
        };
        let second = Order {
            id: 2,
            status: "shipped".to_string(),
            total: 3200,
            version: 4,
            customer_id: Some(42),
            cached_note: "not stored".to_string(),
            items: Vec::new(),
        };
        let first_stored = Order {
            cached_note: String::new(),
            ..first.clone()
        };
        let second_stored = Order {
            cached_note: String::new(),
            ..second.clone()
        };
        db.set::<Order>().add(&first);
        db.set::<Order>().add(&second);
        assert_eq!(db.save_changes().await.unwrap(), 2);

        let loaded = db
            .set::<Order>()
            .find_no_tracking(2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.id, 2);
        assert_eq!(loaded.status, "shipped");
        assert_eq!(loaded.total, 3200);
        assert_eq!(loaded.version, 4);
        assert_eq!(loaded.customer_id, Some(42));
        assert_eq!(loaded.cached_note, "");
        assert!(loaded.items.is_empty());

        let by_status = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.eq("new".to_string()).into_simple_expr())
            .to_list()
            .await
            .unwrap();
        assert_eq!(by_status, vec![first_stored.clone()]);

        let by_suffix = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.ends_with("ped").into_simple_expr())
            .to_list()
            .await
            .unwrap();
        assert_eq!(by_suffix, vec![second_stored.clone()]);

        let by_like = db
            .set::<Order>()
            .query()
            .filter(Order::STATUS.like("%ip%").into_simple_expr())
            .to_list()
            .await
            .unwrap();
        assert_eq!(by_like, vec![second_stored.clone()]);

        let null_customer = db
            .set::<Order>()
            .query()
            .filter(Order::CUSTOMER_ID.is_null().into_simple_expr())
            .to_list()
            .await
            .unwrap();
        assert_eq!(null_customer, vec![first_stored.clone()]);

        let not_null_customer = db
            .set::<Order>()
            .query()
            .filter(Order::CUSTOMER_ID.is_not_null().into_simple_expr())
            .to_list()
            .await
            .unwrap();
        assert_eq!(not_null_customer, vec![second_stored.clone()]);

        let combined = db
            .set::<Order>()
            .query()
            .filter(
                Order::TOTAL
                    .ge(1000_i64)
                    .and(Order::STATUS.ne("new".to_string()))
                    .into_simple_expr(),
            )
            .to_list()
            .await
            .unwrap();
        assert_eq!(combined, vec![second_stored.clone()]);

        let either = db
            .set::<Order>()
            .query()
            .filter(
                Order::ID
                    .lt(2_i64)
                    .or(Order::TOTAL.gt(3000_i64))
                    .into_simple_expr(),
            )
            .to_list()
            .await
            .unwrap();
        assert_eq!(either.len(), 2);

        let bounded = db
            .set::<Order>()
            .query()
            .filter(
                Order::ID
                    .le(2_i64)
                    .and(Order::TOTAL.le(1500_i64))
                    .into_simple_expr(),
            )
            .to_list()
            .await
            .unwrap();
        assert_eq!(bounded, vec![first_stored]);
    })
    .await;
}

#[tokio::test]
async fn composite_key_entities_find_update_and_delete_using_all_key_columns() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        create_order_lines_table(&pool).await;
        let db = DbContext::new(pool);

        let first = OrderLine {
            order_id: 10,
            line_no: 1,
            quantity: 2,
        };
        let second = OrderLine {
            order_id: 10,
            line_no: 2,
            quantity: 5,
        };
        db.set::<OrderLine>().add(&first);
        db.set::<OrderLine>().add(&second);
        assert_eq!(db.save_changes().await.unwrap(), 2);

        let found = db
            .set::<OrderLine>()
            .find_no_tracking((10, 2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found, second);

        let tracked = db.set::<OrderLine>().find((10, 1)).await.unwrap().unwrap();
        assert_eq!(tracked, first);
        assert_eq!(
            db.state_of::<OrderLine>(&(10, 1)),
            Some(EntityState::Unchanged)
        );

        let mut changed = tracked;
        changed.quantity = 9;
        db.set::<OrderLine>().update(&changed);
        assert_eq!(db.save_changes().await.unwrap(), 1);

        let reloaded = db
            .set::<OrderLine>()
            .find_no_tracking((10, 1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reloaded.quantity, 9);

        db.set::<OrderLine>().remove_by_key(&(10, 2));
        assert_eq!(db.save_changes().await.unwrap(), 1);

        let after_delete = db.set::<OrderLine>().to_list().await.unwrap();
        assert_eq!(after_delete.len(), 1);
        assert_eq!(after_delete[0].line_no, 1);
    })
    .await;
}

#[tokio::test]
async fn missing_composite_key_update_reports_concurrency_conflict() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        create_order_lines_table(&pool).await;
        let db = DbContext::new(pool);

        let missing = OrderLine {
            order_id: 99,
            line_no: 7,
            quantity: 1,
        };
        db.set::<OrderLine>().update(&missing);
        let err = db.save_changes().await.unwrap_err();
        assert!(matches!(err, DataError::ConcurrencyConflict(_)));
    })
    .await;
}

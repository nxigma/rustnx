mod common;

use rustnx_data::{
    ColumnType, DataError, DbSet, DbValue, Entity, ModelBuilder, OnModelCreating, Result,
    ValueConverter,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, DbValue)]
struct OrderId(i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, DbValue)]
#[db_value(rename_all = "snake_case")]
enum OrderStatus {
    New,
    InReview,
    #[db_value(rename = "paid_full")]
    Paid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, DbValue)]
#[db_value(repr = i32)]
enum Priority {
    Low = 1,
    Normal = 2,
    High = 3,
}

/// External-style type that does not implement `DbValue` directly.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    host: String,
    port: u16,
}

struct EndpointAsText;

impl ValueConverter for EndpointAsText {
    type Model = Endpoint;
    type Provider = String;

    fn to_provider(model: &Self::Model) -> Self::Provider {
        format!("{}:{}", model.host, model.port)
    }

    fn from_provider(provider: Self::Provider) -> Result<Self::Model> {
        let (host, port_str) = provider
            .split_once(':')
            .ok_or_else(|| DataError::InvalidEntity(format!("invalid endpoint `{provider}`")))?;
        let port = port_str
            .parse::<u16>()
            .map_err(|err| DataError::InvalidEntity(format!("invalid port: {err}")))?;
        Ok(Endpoint {
            host: host.to_string(),
            port,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "domain_orders")]
struct DomainOrder {
    #[key]
    id: OrderId,
    #[column(max_length = 32)]
    status: OrderStatus,
    priority: Priority,
    #[column(converter = EndpointAsText, max_length = 128)]
    webhook: Endpoint,
    #[column(converter = EndpointAsText, max_length = 128)]
    fallback_webhook: Option<Endpoint>,
}

#[derive(rustnx_data::DbContext)]
struct FilteredDomainDb {
    orders: DbSet<DomainOrder>,
}

impl OnModelCreating for FilteredDomainDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_query_filter::<DomainOrder>(|_| Ok(DomainOrder::STATUS.ne(OrderStatus::New)));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BadFacetHolder(i64);

struct HolderAsBigInt;

impl ValueConverter for HolderAsBigInt {
    type Model = BadFacetHolder;
    type Provider = i64;

    fn to_provider(model: &Self::Model) -> Self::Provider {
        model.0
    }

    fn from_provider(provider: Self::Provider) -> Result<Self::Model> {
        Ok(BadFacetHolder(provider))
    }
}

#[derive(Debug, Clone, Entity)]
#[entity(table = "bad_max_length")]
struct BadMaxLengthEntity {
    #[key]
    id: i64,
    #[column(converter = HolderAsBigInt, max_length = 32)]
    holder: BadFacetHolder,
}

#[derive(Debug, Clone, Entity)]
#[entity(table = "bad_precision")]
struct BadPrecisionEntity {
    #[key]
    id: i64,
    #[column(converter = EndpointAsText, precision = 10, scale = 2)]
    endpoint: Endpoint,
}

#[test]
fn converter_facet_mismatch_fails_model_build() {
    let mut m1 = ModelBuilder::new();
    m1.add_entity::<BadMaxLengthEntity>();
    let err1 = m1.build().unwrap_err();
    assert!(err1.to_string().contains("max_length"), "{err1}");

    let mut m2 = ModelBuilder::new();
    m2.add_entity::<BadPrecisionEntity>();
    let err2 = m2.build().unwrap_err();
    assert!(err2.to_string().contains("precision/scale"), "{err2}");
}

#[test]
fn domain_column_metadata_uses_provider_and_derived_store_types() {
    let meta = DomainOrder::metadata();
    assert_eq!(
        meta.column("id").unwrap().column_type,
        Some(ColumnType::BigInt)
    );
    assert_eq!(
        meta.column("status").unwrap().column_type,
        Some(ColumnType::String(Some(32)))
    );
    assert_eq!(
        meta.column("priority").unwrap().column_type,
        Some(ColumnType::Integer)
    );
    assert_eq!(
        meta.column("webhook").unwrap().column_type,
        Some(ColumnType::String(Some(128)))
    );
}

#[tokio::test]
async fn domain_types_work_in_crud_queries_updates_upserts_and_filters() {
    common::for_each_backend(|test_db| async move {
        let db = test_db.context().await;
        db.execute_raw(
            "CREATE TABLE domain_orders (
                id BIGINT PRIMARY KEY,
                status VARCHAR(32) NOT NULL,
                priority INT NOT NULL,
                webhook VARCHAR(128) NOT NULL,
                fallback_webhook VARCHAR(128)
            )",
        )
        .await
        .unwrap();

        let ep1 = Endpoint {
            host: "hooks.example.com".to_string(),
            port: 443,
        };
        let ep2 = Endpoint {
            host: "backup.example.com".to_string(),
            port: 8443,
        };

        let o1 = DomainOrder {
            id: OrderId(1),
            status: OrderStatus::New,
            priority: Priority::Low,
            webhook: ep1.clone(),
            fallback_webhook: Some(ep2.clone()),
        };
        let o2 = DomainOrder {
            id: OrderId(2),
            status: OrderStatus::InReview,
            priority: Priority::High,
            webhook: ep2.clone(),
            fallback_webhook: None,
        };

        let orders = db.set::<DomainOrder>();
        orders.add(&o1);
        orders.add(&o2);
        db.save_changes().await.unwrap();
        db.clear_tracker();

        // find by newtype key
        assert_eq!(
            orders.find_no_tracking(OrderId(1)).await.unwrap(),
            Some(o1.clone())
        );

        // filter by enum & converted external type
        let found = orders
            .as_no_tracking()
            .filter(
                DomainOrder::STATUS
                    .eq(OrderStatus::InReview)
                    .and(DomainOrder::WEBHOOK.eq(ep2.clone())),
            )
            .to_list()
            .await
            .unwrap();
        assert_eq!(found, std::slice::from_ref(&o2));

        // execute_update with enum and converter
        let updated = orders
            .query()
            .filter(DomainOrder::ID.eq(OrderId(1)))
            .execute_update(|s| {
                s.set(DomainOrder::STATUS, OrderStatus::Paid)
                    .set(DomainOrder::PRIORITY, Priority::High)
                    .set(DomainOrder::WEBHOOK, ep2.clone());
            })
            .await
            .unwrap();
        assert_eq!(updated, 1);

        let reloaded = orders.find_no_tracking(OrderId(1)).await.unwrap().unwrap();
        assert_eq!(reloaded.status, OrderStatus::Paid);
        assert_eq!(reloaded.priority, Priority::High);
        assert_eq!(reloaded.webhook, ep2);

        // upsert
        let o3 = DomainOrder {
            id: OrderId(3),
            status: OrderStatus::New,
            priority: Priority::Normal,
            webhook: ep1.clone(),
            fallback_webhook: None,
        };
        orders.upsert(&o3).await.unwrap();

        // global query filter using domain enum
        let filtered_db = FilteredDomainDb::new(db).unwrap();
        let visible = filtered_db
            .orders
            .query()
            .order_by(DomainOrder::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(
            visible.iter().map(|o| o.id).collect::<Vec<_>>(),
            [OrderId(1), OrderId(2)]
        );

        // Invalid enum value in DB fails cleanly
        filtered_db
            .core()
            .execute_raw("UPDATE domain_orders SET status = 'bogus' WHERE id = 2")
            .await
            .unwrap();
        let bad = filtered_db.orders.find_no_tracking(OrderId(2)).await;
        assert!(matches!(bad, Err(DataError::Database(_))));
    })
    .await;
}

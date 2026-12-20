mod common;

use std::sync::Arc;

use common::TestDb;
use rustnx_data::{
    ContextPool, DataServiceCollectionExt, DbContext, DbContextOptions, DbSet, Entity,
    EntityTypeBuilder, EntityTypeConfiguration, ModelBuilder, OnModelCreating,
};
use rustnx_hosting::{Configuration, MemoryConfigurationProvider, Options, ServiceCollection};
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Entity)]
#[entity(table = "widgets")]
struct Widget {
    #[key]
    id: i64,
    name: String,
}

#[derive(Clone, Debug, PartialEq, Entity)]
#[entity(table = "audits")]
struct Audit {
    #[key]
    id: i64,
    code: String,
    note: Option<String>,
}

impl EntityTypeConfiguration for Audit {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder.property(Self::NOTE).has_max_length(160);
        builder.has_unique_index(Self::CODE);
    }
}

#[derive(rustnx_data::DbContext)]
struct SalesDbContext {
    pub widgets: DbSet<Widget>,
    pub audits: DbSet<Audit>,
}

impl OnModelCreating for SalesDbContext {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_default_schema("sales");
    }
}

#[derive(rustnx_data::DbContext)]
struct BillingDbContext {
    pub widgets: DbSet<Widget>,
}

#[tokio::test]
async fn derived_contexts_have_separate_pools_trackers_and_models() {
    common::for_each_backend(|sales_db| async move {
        let billing_db = TestDb::create(sales_db.backend()).await;
        let sales_conn = sales_db.connection_string().to_string();
        let billing_conn = billing_db.connection_string().to_string();

        let mut services = ServiceCollection::new();
        services.add_db_context::<SalesDbContext>(move |options| {
            options.connection_string = sales_conn.clone();
            options.max_connections = 1;
            options.min_connections = 1;
        });
        services.add_db_context::<BillingDbContext>(move |options| {
            options.connection_string = billing_conn.clone();
            options.max_connections = 1;
            options.min_connections = 1;
        });
        let provider = services.build();

        let scope = provider.create_scope();
        let sales = scope.get::<SalesDbContext>().unwrap();
        let billing = scope.get::<BillingDbContext>().unwrap();

        assert!(!std::ptr::eq(sales.pool(), billing.pool()));

        let sales_model = sales.model().unwrap();
        assert_eq!(sales_model.default_schema, Some("sales"));
        let audit_meta = sales_model.entity("audits").unwrap();
        assert_eq!(
            audit_meta
                .columns
                .iter()
                .find(|column| column.name == "note")
                .unwrap()
                .max_length,
            Some(160)
        );
        assert!(
            audit_meta
                .indexes
                .iter()
                .any(|index| { index.unique && index.columns == ["code"] })
        );
        assert!(sales_model.entity("widgets").is_some());
        assert!(billing.model().unwrap().default_schema.is_none());

        let cached_sales = Arc::clone(&sales.core().model_arc().unwrap());
        let cached_billing = Arc::clone(&billing.core().model_arc().unwrap());
        assert_ne!(Arc::as_ptr(&cached_sales), Arc::as_ptr(&cached_billing));

        sales
            .core()
            .execute_raw("CREATE TABLE widgets (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL)")
            .await
            .unwrap();
        sales
            .core()
            .execute_raw("CREATE TABLE audits (id BIGINT PRIMARY KEY, code VARCHAR(255) NOT NULL, note VARCHAR(255))")
            .await
            .unwrap();
        billing
            .core()
            .execute_raw("CREATE TABLE widgets (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL)")
            .await
            .unwrap();

        sales.widgets.add(&Widget {
            id: 1,
            name: "sales".to_string(),
        });
        assert_eq!(sales.core().tracked_count(), 1);
        assert_eq!(billing.core().tracked_count(), 0);
        sales.core().save_changes().await.unwrap();

        assert!(billing.widgets.to_list().await.unwrap().is_empty());
        billing.widgets.add(&Widget {
            id: 1,
            name: "billing".to_string(),
        });
        billing.core().save_changes().await.unwrap();

        let sales_rows = sales.widgets.to_list().await.unwrap();
        assert_eq!(sales_rows[0].name, "sales");
        let billing_rows = billing.widgets.to_list().await.unwrap();
        assert_eq!(billing_rows[0].name, "billing");

        drop(sales);
        drop(billing);
        drop(scope);

        let next_scope = provider.create_scope();
        let sales_next = next_scope.get::<SalesDbContext>().unwrap();
        assert_eq!(sales_next.core().tracked_count(), 0);
        let next_model = sales_next.core().model_arc().unwrap();
        assert!(Arc::ptr_eq(&cached_sales, &next_model));
        assert_eq!(sales_next.widgets.count().await.unwrap(), 1);
        assert_eq!(sales_next.audits.to_list().await.unwrap().len(), 0);

        billing_db.cleanup().await;
    })
    .await;
}

#[tokio::test]
async fn untyped_registration_still_resolves_plain_db_context() {
    common::for_each_backend(|test_db| async move {
        let conn = test_db.connection_string().to_string();
        let mut services = ServiceCollection::new();
        services.add_db_context::<()>(move |options| {
            options.connection_string = conn.clone();
            options.max_connections = 1;
            options.min_connections = 1;
        });
        let provider = services.build();
        let scope = provider.create_scope();
        let context = scope.get::<DbContext>().unwrap();
        context
            .execute_raw("CREATE TABLE notes (id BIGINT PRIMARY KEY)")
            .await
            .unwrap();
        let row_count = context
            .execute_raw("INSERT INTO notes (id) VALUES (1)")
            .await
            .unwrap();
        assert_eq!(row_count, 1);
    })
    .await;
}

#[tokio::test]
async fn typed_configuration_binding_needs_no_serde_bound_on_context() {
    common::for_each_backend(|test_db| async move {
        let conn = test_db.connection_string().to_string();
        let config = Configuration::new();
        config
            .add_provider(MemoryConfigurationProvider::new(json!({
                "SalesDatabase": {
                    "connection_string": conn,
                    "max_connections": 3
                }
            })))
            .unwrap();

        let mut services = ServiceCollection::new();
        services.add_instance(config);
        services.add_db_context_from_configuration::<SalesDbContext>("SalesDatabase");
        let provider = services.build();
        let options = provider
            .get::<Options<DbContextOptions<SalesDbContext>>>()
            .unwrap();
        assert_eq!(options.connection_string, test_db.connection_string());
        assert_eq!(options.max_connections, 3);

        let pool = provider.get::<ContextPool<SalesDbContext>>().unwrap();
        assert_eq!(pool.pool().backend(), test_db.backend().as_db_backend());
        let scope = provider.create_scope();
        let context = scope.get::<SalesDbContext>().unwrap();
        context
            .core()
            .execute_raw("CREATE TABLE configured (id BIGINT PRIMARY KEY)")
            .await
            .unwrap();
    })
    .await;
}

#[tokio::test]
async fn plain_db_context_registers_like_add_db_context_of_db_context() {
    common::for_each_backend(|test_db| async move {
        let conn = test_db.connection_string().to_string();
        let mut services = ServiceCollection::new();
        services.add_db_context::<DbContext>(move |options| {
            options.connection_string = conn.clone();
            options.query_tracking_behavior = rustnx_data::QueryTrackingBehavior::NoTracking;
        });
        let provider = services.build();
        let options = provider
            .get::<Options<DbContextOptions<DbContext>>>()
            .unwrap();
        assert_eq!(options.connection_string, test_db.connection_string());

        let scope = provider.create_scope();
        let context = scope.get::<DbContext>().unwrap();
        assert_eq!(
            context.query_tracking_behavior(),
            rustnx_data::QueryTrackingBehavior::NoTracking
        );
        context
            .execute_raw("CREATE TABLE plain (id BIGINT PRIMARY KEY)")
            .await
            .unwrap();
    })
    .await;
}

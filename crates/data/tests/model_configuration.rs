use std::sync::atomic::{AtomicUsize, Ordering};

use rustnx_data::{
    Column, DataError, DeleteBehavior, EntityTypeBuilder, EntityTypeConfiguration, ModelBuilder,
    OnModelCreating, RelationKind, cached_model_for,
};

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "customers")]
struct Customer {
    #[key]
    id: i64,
    name: String,
    email: String,
    #[navigation]
    orders: Vec<Order>,
}

impl EntityTypeConfiguration for Customer {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder.property(Customer::EMAIL).has_max_length(255);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer_id: i64,
    status: String,
    total_amount: i64,
    created_at: i64,
    #[navigation]
    customer: Option<Customer>,
}

impl EntityTypeConfiguration for Order {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder.property(Order::STATUS).has_max_length(32);
        builder.property(Order::TOTAL_AMOUNT).has_precision(18, 2);
        builder.has_index((Order::CUSTOMER_ID, Order::CREATED_AT));
        builder
            .has_one(Order::CUSTOMER)
            .with_many(Customer::ORDERS)
            .has_foreign_key(Order::CUSTOMER_ID)
            .on_delete(DeleteBehavior::Restrict);
    }
}

#[test]
fn configuration_builds_expected_metadata() {
    let mut model = ModelBuilder::new();
    model.has_default_schema("sales");
    model.add_configured::<Customer>();
    model.add_configured::<Order>();
    let model = model.build().unwrap();

    assert_eq!(model.default_schema, Some("sales"));
    assert_eq!(model.entities.len(), 2);

    let customer = model.entity("customers").unwrap();
    let email = customer.column("email").unwrap();
    assert_eq!(email.max_length, Some(255));
    assert_eq!(customer.relations.len(), 1);
    let orders_relation = &customer.relations[0];
    assert_eq!(orders_relation.name, "orders");
    assert_eq!(orders_relation.target, std::any::type_name::<Order>());
    assert_eq!(orders_relation.kind, RelationKind::HasMany);
    assert_eq!(orders_relation.inverse, Some("customer"));
    assert_eq!(orders_relation.foreign_key, None);
    assert_eq!(orders_relation.delete_behavior, None);

    let order = model.entity("orders").unwrap();
    assert_eq!(order.key.columns, vec!["id"]);

    let status = order.column("status").unwrap();
    assert_eq!(status.max_length, Some(32));

    let total = order.column("total_amount").unwrap();
    assert_eq!(total.precision, Some(18));
    assert_eq!(total.scale, Some(2));

    assert_eq!(order.indexes.len(), 1);
    let index = &order.indexes[0];
    assert_eq!(index.columns, vec!["customer_id", "created_at"]);
    assert!(!index.unique);
    assert_eq!(index.name, None);

    assert_eq!(order.relations.len(), 1);
    let customer_relation = &order.relations[0];
    assert_eq!(customer_relation.name, "customer");
    assert_eq!(customer_relation.target, std::any::type_name::<Customer>());
    assert_eq!(customer_relation.kind, RelationKind::HasOne);
    assert_eq!(customer_relation.foreign_key, Some("customer_id"));
    assert_eq!(customer_relation.principal_key, None);
    assert_eq!(customer_relation.inverse, Some("orders"));
    assert_eq!(
        customer_relation.delete_behavior,
        Some(DeleteBehavior::Restrict)
    );
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "order_lines")]
struct OrderLine {
    #[key]
    id: i64,
    order_id: i64,
    line_no: i32,
    quantity: i64,
}

#[test]
fn has_key_and_index_build_composite_key_metadata() {
    let mut model = ModelBuilder::new();
    model.add_entity_with::<OrderLine>(|builder| {
        builder.has_key((OrderLine::ORDER_ID, OrderLine::LINE_NO));
        builder.has_unique_index((OrderLine::ORDER_ID, OrderLine::LINE_NO));
    });
    let model = model.build().unwrap();

    let line = model.entity("order_lines").unwrap();
    assert_eq!(line.key.columns, vec!["order_id", "line_no"]);
    assert_eq!(line.indexes.len(), 1);
    assert_eq!(line.indexes[0].columns, vec!["order_id", "line_no"]);
    assert!(line.indexes[0].unique);
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "invalid_property_entities")]
struct InvalidPropertyEntity {
    #[key]
    id: i64,
}

#[test]
fn unmapped_property_column_is_invalid() {
    let mut model = ModelBuilder::new();
    model.add_entity_with::<InvalidPropertyEntity>(|builder| {
        builder
            .property(Column::<InvalidPropertyEntity, i64>::new("missing"))
            .has_max_length(10);
    });
    let err = model.build().unwrap_err();
    let DataError::InvalidEntity(message) = err else {
        panic!("expected InvalidEntity, got {err:?}");
    };
    assert!(
        message.contains("does not map column 'missing'"),
        "{message}"
    );
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "invalid_index_entities")]
struct InvalidIndexEntity {
    #[key]
    id: i64,
    value: i64,
}

#[test]
fn index_with_unmapped_column_is_invalid() {
    let mut model = ModelBuilder::new();
    model.add_entity_with::<InvalidIndexEntity>(|builder| {
        builder.has_index(Column::<InvalidIndexEntity, i64>::new("missing"));
    });
    let err = model.build().unwrap_err();
    let DataError::InvalidEntity(message) = err else {
        panic!("expected InvalidEntity, got {err:?}");
    };
    assert!(message.contains("index column 'missing'"), "{message}");
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "duplicate_table_entities")]
struct DuplicateEntityA {
    #[key]
    id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "duplicate_table_entities")]
struct DuplicateEntityB {
    #[key]
    id: i64,
}

#[test]
fn duplicate_table_names_are_invalid() {
    let mut model = ModelBuilder::new();
    model.add_entity::<DuplicateEntityA>();
    model.add_entity::<DuplicateEntityB>();
    let err = model.build().unwrap_err();
    let DataError::InvalidEntity(message) = err else {
        panic!("expected InvalidEntity, got {err:?}");
    };
    assert!(
        message.contains("duplicate table name 'duplicate_table_entities'"),
        "{message}"
    );
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "fk_parents")]
struct FkParent {
    #[key]
    id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "fk_children")]
struct FkChild {
    #[key]
    id: i64,
    parent_id: i64,
    #[navigation]
    parent: Option<FkParent>,
}

#[test]
fn has_one_relation_without_foreign_key_is_invalid() {
    let mut model = ModelBuilder::new();
    model.add_entity::<FkParent>();
    model.add_entity_with::<FkChild>(|builder| {
        builder.has_one(FkChild::PARENT);
    });
    let err = model.build().unwrap_err();
    let DataError::InvalidEntity(message) = err else {
        panic!("expected InvalidEntity, got {err:?}");
    };
    assert!(
        message.contains("relation 'parent'") && message.contains("missing a foreign key"),
        "{message}"
    );
}

#[test]
fn has_foreign_key_with_unmapped_column_is_invalid() {
    let mut model = ModelBuilder::new();
    model.add_entity::<FkParent>();
    model.add_entity_with::<FkChild>(|builder| {
        builder
            .has_one(FkChild::PARENT)
            .has_foreign_key(Column::<FkChild, i64>::new("missing"));
    });
    let err = model.build().unwrap_err();
    let DataError::InvalidEntity(message) = err else {
        panic!("expected InvalidEntity, got {err:?}");
    };
    assert!(
        message.contains("unknown foreign key column 'missing'"),
        "{message}"
    );
}

static CACHE_CALLS: AtomicUsize = AtomicUsize::new(0);
static OTHER_CACHE_CALLS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "cache_entities")]
struct CacheEntity {
    #[key]
    id: i64,
}

struct CacheContext;

impl OnModelCreating for CacheContext {
    fn on_model_creating(model: &mut ModelBuilder) {
        CACHE_CALLS.fetch_add(1, Ordering::SeqCst);
        model.has_default_schema("cache_schema");
        model.add_entity::<CacheEntity>();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, rustnx_data::Entity)]
#[entity(table = "other_cache_entities")]
struct OtherCacheEntity {
    #[key]
    id: i64,
}

struct OtherCacheContext;

impl OnModelCreating for OtherCacheContext {
    fn on_model_creating(model: &mut ModelBuilder) {
        OTHER_CACHE_CALLS.fetch_add(1, Ordering::SeqCst);
        model.add_entity::<OtherCacheEntity>();
    }
}

#[test]
fn cached_model_runs_on_model_creating_once_per_context_type() {
    let first = cached_model_for::<CacheContext>().unwrap();
    let second = cached_model_for::<CacheContext>().unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(CACHE_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(first.default_schema, Some("cache_schema"));
    assert!(first.entity("cache_entities").is_some());

    let other = cached_model_for::<OtherCacheContext>().unwrap();
    assert_eq!(OTHER_CACHE_CALLS.load(Ordering::SeqCst), 1);
    assert!(other.entity("other_cache_entities").is_some());
    assert_eq!(CACHE_CALLS.load(Ordering::SeqCst), 1);
}

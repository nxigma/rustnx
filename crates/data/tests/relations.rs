mod common;

use std::sync::Arc;

use common::TestDb;
use futures_util::StreamExt;
use rustnx_data::{
    Column, DataError, DbContext, DbSet, Entity, EntityState, EntityTypeBuilder,
    EntityTypeConfiguration, ModelBuilder, Navigation, OnModelCreating, RelationKind,
};

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "customers")]
struct Customer {
    #[key]
    id: i64,
    name: String,
    deleted_at: Option<i64>,
    #[navigation]
    orders: Vec<Order>,
    #[navigation]
    profile: Option<Box<Profile>>,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "profiles")]
struct Profile {
    #[key]
    id: i64,
    customer_id: i64,
    bio: String,
    #[navigation]
    customer: Option<Customer>,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer_id: Option<i64>,
    tenant: String,
    #[navigation]
    customer: Option<Customer>,
    #[navigation]
    items: Vec<OrderItem>,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "order_items")]
struct OrderItem {
    #[key]
    id: i64,
    /// Narrower than `orders.id` on purpose: join values are normalized.
    order_id: i32,
    line_no: i64,
    product_sku: String,
    quantity: i64,
    #[navigation]
    product: Option<Product>,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "products")]
struct Product {
    #[key]
    id: i64,
    sku: String,
    name: String,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "employees")]
struct Employee {
    #[key]
    id: i64,
    name: String,
    manager_id: Option<i64>,
    #[navigation]
    manager: Option<Box<Employee>>,
    #[navigation]
    reports: Vec<Employee>,
}

impl EntityTypeConfiguration for Profile {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        // One-to-one, configured from the dependent side.
        builder
            .has_one(Profile::CUSTOMER)
            .with_one(Customer::PROFILE)
            .has_foreign_key(Profile::CUSTOMER_ID);
    }
}

impl EntityTypeConfiguration for Order {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder
            .has_one(Order::CUSTOMER)
            .with_many(Customer::ORDERS)
            .has_foreign_key(Order::CUSTOMER_ID);
        // One-to-many configured from the principal side, without an inverse navigation.
        builder
            .has_many(Order::ITEMS)
            .has_foreign_key(OrderItem::ORDER_ID);
    }
}

impl EntityTypeConfiguration for OrderItem {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder
            .has_one(OrderItem::PRODUCT)
            .has_foreign_key(OrderItem::PRODUCT_SKU)
            .has_principal_key(Product::SKU);
    }
}

impl EntityTypeConfiguration for Employee {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder
            .has_one(Employee::MANAGER)
            .with_many(Employee::REPORTS)
            .has_foreign_key(Employee::MANAGER_ID);
    }
}

#[derive(Debug, Clone)]
struct TenantId(String);

#[derive(rustnx_data::DbContext)]
struct ShopDb {
    customers: DbSet<Customer>,
    profiles: DbSet<Profile>,
    orders: DbSet<Order>,
    order_items: DbSet<OrderItem>,
    products: DbSet<Product>,
    employees: DbSet<Employee>,
}

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_query_filter::<Customer>(|_| Ok(Customer::DELETED_AT.is_null()));
        model.has_query_filter::<Order>(|f| {
            Ok(Order::TENANT.eq(f.require::<TenantId>()?.0.clone()))
        });
    }
}

fn customer(id: i64, name: &str) -> Customer {
    Customer {
        id,
        name: name.to_string(),
        deleted_at: None,
        orders: Vec::new(),
        profile: None,
    }
}

fn order(id: i64, customer_id: Option<i64>, tenant: &str) -> Order {
    Order {
        id,
        customer_id,
        tenant: tenant.to_string(),
        customer: None,
        items: Vec::new(),
    }
}

fn item(id: i64, order_id: i32, line_no: i64, sku: &str, quantity: i64) -> OrderItem {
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

fn employee(id: i64, name: &str, manager_id: Option<i64>) -> Employee {
    Employee {
        id,
        name: name.to_string(),
        manager_id,
        manager: None,
        reports: Vec::new(),
    }
}

async fn create_schema(db: &DbContext) {
    for sql in [
        "CREATE TABLE customers (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, deleted_at BIGINT)",
        "CREATE TABLE profiles (id BIGINT PRIMARY KEY, customer_id BIGINT NOT NULL, bio VARCHAR(255) NOT NULL)",
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer_id BIGINT, tenant VARCHAR(64) NOT NULL)",
        "CREATE TABLE order_items (id BIGINT PRIMARY KEY, order_id INTEGER NOT NULL, line_no BIGINT NOT NULL, product_sku VARCHAR(64) NOT NULL, quantity BIGINT NOT NULL)",
        "CREATE TABLE products (id BIGINT PRIMARY KEY, sku VARCHAR(64) NOT NULL, name VARCHAR(255) NOT NULL)",
        "CREATE TABLE employees (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, manager_id BIGINT)",
    ] {
        db.execute_raw(sql).await.unwrap();
    }
}

/// A context with the schema and seed data, filtered to tenant `t1`.
async fn shop(test_db: Arc<TestDb>) -> ShopDb {
    let core = test_db.context().await;
    create_schema(&core).await;
    let db = ShopDb::new(core).unwrap();
    db.core().set_filter_value(TenantId("t1".to_string()));

    let mut gone = customer(3, "gone");
    gone.deleted_at = Some(1);
    db.customers
        .upsert_many(&[customer(1, "alice"), customer(2, "bob"), gone])
        .await
        .unwrap();
    db.profiles
        .upsert_many(&[Profile {
            id: 10,
            customer_id: 1,
            bio: "likes tea".to_string(),
            customer: None,
        }])
        .await
        .unwrap();
    db.orders
        .upsert_many(&[
            order(100, Some(1), "t1"),
            order(101, Some(1), "t1"),
            order(102, Some(2), "t1"),
            order(103, None, "t1"),
            order(104, Some(3), "t1"),
            order(105, Some(1), "t2"),
        ])
        .await
        .unwrap();
    db.order_items
        .upsert_many(&[
            item(1, 100, 2, "TEA", 1),
            item(2, 100, 1, "MUG", 2),
            item(3, 100, 3, "TEA", 0),
            item(4, 101, 1, "MUG", 1),
        ])
        .await
        .unwrap();
    db.products
        .upsert_many(&[product(1, "TEA", "Green tea"), product(2, "MUG", "Mug")])
        .await
        .unwrap();
    db.employees
        .upsert_many(&[
            employee(1, "ceo", None),
            employee(2, "cto", Some(1)),
            employee(3, "dev", Some(2)),
            employee(4, "ops", Some(2)),
        ])
        .await
        .unwrap();
    db
}

fn ids<T>(items: &[T], id: impl Fn(&T) -> i64) -> Vec<i64> {
    items.iter().map(id).collect()
}

#[tokio::test]
async fn include_loads_references_and_collections() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;

        let orders = db
            .orders
            .query()
            .include(Order::CUSTOMER)
            .order_by(Order::ID)
            .to_list()
            .await
            .unwrap();
        let customers: Vec<Option<&str>> = orders
            .iter()
            .map(|o| o.customer.as_ref().map(|c| c.name.as_str()))
            .collect();
        // 103 has no customer; 104's customer is soft-deleted; 105 is another tenant's.
        assert_eq!(
            customers,
            [Some("alice"), Some("alice"), Some("bob"), None, None]
        );

        let customers = db
            .customers
            .query()
            .include(Customer::ORDERS)
            .include(Customer::PROFILE)
            .order_by(Customer::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(ids(&customers, |c| c.id), [1, 2]);
        let mut alice_orders = ids(&customers[0].orders, |o| o.id);
        alice_orders.sort();
        assert_eq!(alice_orders, [100, 101], "t2's order 105 is filtered out");
        assert_eq!(ids(&customers[1].orders, |o| o.id), [102]);
        assert_eq!(
            customers[0].profile.as_ref().map(|p| p.bio.as_str()),
            Some("likes tea")
        );
        assert!(customers[1].profile.is_none());
    })
    .await;
}

#[tokio::test]
async fn one_to_one_loads_from_the_dependent_side() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let profile = db
            .profiles
            .query()
            .include(Profile::CUSTOMER)
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(profile.customer.map(|c| c.name), Some("alice".to_string()));
    })
    .await;
}

#[tokio::test]
async fn include_with_filters_orders_and_nests() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let order = db
            .orders
            .query()
            .filter(Order::ID.eq(100))
            .include_with(Order::ITEMS, |items| {
                items
                    .filter(OrderItem::QUANTITY.gt(0))
                    .order_by(OrderItem::LINE_NO)
                    .include(OrderItem::PRODUCT)
            })
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        let lines: Vec<(i64, Option<&str>)> = order
            .items
            .iter()
            .map(|i| (i.line_no, i.product.as_ref().map(|p| p.name.as_str())))
            .collect();
        // Line 3 has quantity 0; products are joined on their SKU (an alternate key).
        assert_eq!(lines, [(1, Some("Mug")), (2, Some("Green tea"))]);

        let rejected = db
            .orders
            .query()
            .include_with(Order::ITEMS, |items| items.take(1))
            .to_list()
            .await;
        assert!(
            matches!(&rejected, Err(DataError::InvalidEntity(m)) if m.contains("remove take()")),
            "{rejected:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn self_references_load_both_directions() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let cto = db
            .employees
            .query()
            .filter(Employee::ID.eq(2))
            .include(Employee::MANAGER)
            .include_with(Employee::REPORTS, |reports| reports.order_by(Employee::ID))
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cto.manager.map(|m| m.name), Some("ceo".to_string()));
        assert_eq!(ids(&cto.reports, |e| e.id), [3, 4]);
    })
    .await;
}

#[tokio::test]
async fn ignore_query_filters_reaches_included_entities() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let orders = db
            .orders
            .query()
            .ignore_query_filters()
            .filter(Order::ID.is_in([104, 105]))
            .include(Order::CUSTOMER)
            .order_by(Order::ID)
            .to_list()
            .await
            .unwrap();
        let customers: Vec<Option<&str>> = orders
            .iter()
            .map(|o| o.customer.as_ref().map(|c| c.name.as_str()))
            .collect();
        assert_eq!(customers, [Some("gone"), Some("alice")]);

        // Without the tenant value, the included orders' filter fails the query.
        let untenanted = ShopDb::new(DbContext::new(db.core().pool().clone())).unwrap();
        let result = untenanted
            .customers
            .query()
            .include(Customer::ORDERS)
            .to_list()
            .await;
        assert!(matches!(result, Err(DataError::InvalidEntity(m)) if m.contains("TenantId")));
    })
    .await;
}

#[tokio::test]
async fn included_entities_follow_query_tracking() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        db.orders
            .query()
            .as_no_tracking()
            .include(Order::CUSTOMER)
            .to_list()
            .await
            .unwrap();
        assert_eq!(db.core().state_of::<Customer>(&1), None);

        // A tracked, modified entity is not reset by a later include.
        let mut bob = db.customers.find(2).await.unwrap().unwrap();
        bob.name = "robert".to_string();
        db.customers.update(&bob);
        db.orders
            .query()
            .include(Order::CUSTOMER)
            .to_list()
            .await
            .unwrap();
        assert_eq!(
            db.core().state_of::<Customer>(&1),
            Some(EntityState::Unchanged)
        );
        assert_eq!(
            db.core().state_of::<Customer>(&2),
            Some(EntityState::Modified)
        );
        db.core().save_changes().await.unwrap();
        let stored = db.customers.find_no_tracking(2).await.unwrap().unwrap();
        assert_eq!(stored.name, "robert");
    })
    .await;
}

#[tokio::test]
async fn includes_load_in_chunks() {
    common::for_each_backend(|test_db| async move {
        let core = test_db.context().await;
        create_schema(&core).await;
        let db = ShopDb::new(core).unwrap();
        db.core().set_filter_value(TenantId("t1".to_string()));
        let customers: Vec<Customer> = (1..=2_500).map(|id| customer(id, "c")).collect();
        let orders: Vec<Order> = (1..=2_500).map(|id| order(id, Some(id), "t1")).collect();
        for chunk in customers.chunks(500) {
            db.customers.upsert_many(chunk).await.unwrap();
        }
        for chunk in orders.chunks(500) {
            db.orders.upsert_many(chunk).await.unwrap();
        }
        let loaded = db
            .customers
            .query()
            .as_no_tracking()
            .include(Customer::ORDERS)
            .to_list()
            .await
            .unwrap();
        assert_eq!(loaded.len(), 2_500);
        assert!(
            loaded
                .iter()
                .all(|c| c.orders.len() == 1 && c.orders[0].customer_id == Some(c.id))
        );
    })
    .await;
}

#[tokio::test]
async fn stream_with_includes_fails() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let rows: Vec<_> = db
            .orders
            .query()
            .include(Order::CUSTOMER)
            .stream()
            .collect()
            .await;
        assert!(
            matches!(rows.as_slice(), [Err(DataError::InvalidEntity(m))] if m.contains("stream()"))
        );
    })
    .await;
}

#[tokio::test]
async fn include_needs_a_model_and_a_loadable_navigation() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let plain = DbContext::new(db.core().pool().clone());
        let result = plain
            .set::<Product>()
            .query()
            .include(Navigation::<Product, Customer>::with_setter(
                "x",
                RelationKind::HasOne,
                |_, _| {},
            ))
            .to_list()
            .await;
        assert!(matches!(result, Err(DataError::InvalidEntity(m)) if m.contains("needs the context's model")));

        let manual = db
            .orders
            .query()
            .include(Navigation::<Order, Customer>::new("customer", RelationKind::HasOne))
            .to_list()
            .await;
        assert!(matches!(manual, Err(DataError::InvalidEntity(m)) if m.contains("Navigation::with_setter")));
    })
    .await;
}

#[tokio::test]
async fn is_in_and_not_in() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let found = db
            .products
            .query()
            .filter(Product::SKU.is_in(["TEA", "NOPE"]))
            .select(Product::ID)
            .to_list::<i64>()
            .await
            .unwrap();
        assert_eq!(found, [1]);
        let none = db
            .products
            .query()
            .filter(Product::ID.is_in(Vec::<i64>::new()));
        assert_eq!(none.clone().count().await.unwrap(), 0);
        let all = db
            .products
            .query()
            .filter(Product::ID.not_in(Vec::<i64>::new()));
        assert_eq!(all.count().await.unwrap(), 2);
        let others = db
            .products
            .query()
            .filter(Product::SKU.not_in(["TEA"]))
            .select(Product::SKU)
            .to_list::<String>()
            .await
            .unwrap();
        assert_eq!(others, ["MUG"]);
    })
    .await;
}

// ---- model validation ----

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "parents")]
struct Parent {
    #[key]
    id: i64,
    #[navigation]
    children: Vec<Child>,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "children")]
struct Child {
    #[key]
    id: i64,
    parent_code: String,
    #[navigation]
    parent: Option<Parent>,
}

#[test]
fn incompatible_key_types_fail_the_build() {
    let mut model = ModelBuilder::new();
    model.add_entity::<Parent>();
    model.add_entity_with::<Child>(|builder| {
        builder
            .has_one(Child::PARENT)
            .with_many(Parent::CHILDREN)
            .has_foreign_key(Child::PARENT_CODE);
    });
    let err = model.build().unwrap_err().to_string();
    assert!(err.contains("incompatible types"), "{err}");
    assert_eq!(
        err.matches("incompatible types").count(),
        2,
        "both navigations: {err}"
    );
}

#[test]
fn unknown_principal_key_fails_the_build() {
    let mut model = ModelBuilder::new();
    model.add_entity::<Parent>();
    model.add_entity_with::<Child>(|builder| {
        builder
            .has_one(Child::PARENT)
            .has_foreign_key(Child::PARENT_CODE)
            .has_principal_key(Column::<Parent, String>::new("code"));
    });
    let err = model.build().unwrap_err().to_string();
    assert!(err.contains("unknown foreign key column 'code'"), "{err}");
}

#[test]
fn wrong_navigation_kinds_fail_the_build() {
    let mut model = ModelBuilder::new();
    model.add_entity::<Child>();
    model.add_entity_with::<Parent>(|builder| {
        builder.has_one(Navigation::<Parent, Child>::new(
            "children",
            RelationKind::HasMany,
        ));
    });
    let err = model.build().unwrap_err().to_string();
    assert!(err.contains("is not a reference"), "{err}");
}

#[tokio::test]
async fn unconfigured_collections_fail_when_included() {
    // `Parent::CHILDREN` is never given a foreign key: the model builds, include fails.
    #[derive(rustnx_data::DbContext)]
    struct FamilyDb {
        parents: DbSet<Parent>,
    }
    common::for_each_backend(|test_db| async move {
        let core = test_db.context().await;
        core.execute_raw("CREATE TABLE parents (id BIGINT PRIMARY KEY)")
            .await
            .unwrap();
        let db = FamilyDb::new(core).unwrap();
        let result = db.parents.query().include(Parent::CHILDREN).to_list().await;
        assert!(
            matches!(&result, Err(DataError::InvalidEntity(m)) if m.contains("not an entity of this model")),
            "{result:?}"
        );
    })
    .await;
}

// ---- navigation expressions ----

async fn order_ids(query: rustnx_data::DbQuery<Order>) -> Vec<i64> {
    query
        .order_by(Order::ID)
        .select(Order::ID)
        .to_list::<i64>()
        .await
        .unwrap()
}

#[tokio::test]
async fn then_filters_through_a_reference() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let alice = db
            .orders
            .query()
            .filter(Order::CUSTOMER.then(Customer::NAME).eq("alice"));
        assert_eq!(order_ids(alice).await, [100, 101]);

        // 103 has no customer and 104's customer is soft-deleted (the target's filter applies).
        let orphaned = db
            .orders
            .query()
            .filter(Order::CUSTOMER.then(Customer::NAME).is_null());
        assert_eq!(order_ids(orphaned).await, [103, 104]);

        let names = db
            .orders
            .query()
            // Where NULLs sort differs per database, so leave them out.
            .filter(Order::CUSTOMER.then(Customer::NAME).is_not_null())
            .order_by_desc(Order::CUSTOMER.then(Customer::NAME))
            .then_by(Order::ID)
            .select((Order::ID, Order::CUSTOMER.then(Customer::NAME)))
            .to_list::<(i64, Option<String>)>()
            .await
            .unwrap();
        assert_eq!(
            names,
            [
                (102, Some("bob".to_string())),
                (100, Some("alice".to_string())),
                (101, Some("alice".to_string())),
            ]
        );
    })
    .await;
}

#[tokio::test]
async fn collection_aggregates_and_predicates() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let counts = db
            .customers
            .query()
            .order_by_desc(Customer::ORDERS.count())
            .then_by(Customer::ID)
            .select((Customer::ID, Customer::ORDERS.count()))
            .to_list::<(i64, i64)>()
            .await
            .unwrap();
        // Alice's t2 order is hidden by the tenant filter inside the subquery.
        assert_eq!(counts, [(1, 2), (2, 1)]);

        let with_free_lines = db
            .orders
            .query()
            .filter(Order::ITEMS.any_where(OrderItem::QUANTITY.eq(0)));
        assert_eq!(order_ids(with_free_lines).await, [100]);

        let all_paid = db
            .orders
            .query()
            .filter(Order::ITEMS.all(OrderItem::QUANTITY.gt(0)));
        assert_eq!(order_ids(all_paid).await, [101, 102, 103, 104]);

        let with_items = db.orders.query().filter(Order::ITEMS.any());
        assert_eq!(order_ids(with_items).await, [100, 101]);
        let without = db.orders.query().filter(!Order::ITEMS.any());
        assert_eq!(order_ids(without).await, [102, 103, 104]);
        let without_method = db.orders.query().filter(Order::ITEMS.any().not());
        assert_eq!(order_ids(without_method).await, [102, 103, 104]);

        let big = db
            .orders
            .query()
            .filter(Order::ITEMS.sum(OrderItem::QUANTITY).ge(3));
        assert_eq!(order_ids(big).await, [100]);
        let none = db
            .orders
            .query()
            .filter(Order::ITEMS.sum(OrderItem::QUANTITY).eq(0));
        assert_eq!(order_ids(none).await, [102, 103, 104], "an empty sum is 0");
        let two_lines = db
            .orders
            .query()
            .filter(Order::ITEMS.count_where(OrderItem::QUANTITY.gt(0)).eq(2));
        assert_eq!(order_ids(two_lines).await, [100]);
        let quantities = db
            .orders
            .query()
            .filter(Order::ID.is_in([100, 102]))
            .order_by(Order::ID)
            .select((Order::ITEMS.sum(OrderItem::QUANTITY), Order::ITEMS.count()))
            .to_list::<(i64, i64)>()
            .await
            .unwrap();
        assert_eq!(quantities, [(3, 3), (0, 0)]);
        let max_line = db
            .orders
            .query()
            .filter(Order::ITEMS.max(OrderItem::LINE_NO).eq(3));
        assert_eq!(order_ids(max_line).await, [100]);
    })
    .await;
}

#[tokio::test]
async fn navigations_nest_and_self_reference() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let mug_buyers = db
            .customers
            .query()
            .filter(Customer::ORDERS.any_where(
                Order::ITEMS.any_where(OrderItem::PRODUCT.then(Product::NAME).eq("Mug")),
            ))
            .select(Customer::ID)
            .to_list::<i64>()
            .await
            .unwrap();
        assert_eq!(mug_buyers, [1]);

        let managers = db
            .employees
            .query()
            .filter(Employee::REPORTS.any())
            .order_by(Employee::ID)
            .select(Employee::ID)
            .to_list::<i64>()
            .await
            .unwrap();
        assert_eq!(managers, [1, 2]);
        let under_cto = db
            .employees
            .query()
            .filter(Employee::MANAGER.then(Employee::NAME).eq("cto"))
            .order_by(Employee::ID)
            .select(Employee::ID)
            .to_list::<i64>()
            .await
            .unwrap();
        assert_eq!(under_cto, [3, 4]);
    })
    .await;
}

#[tokio::test]
async fn navigation_sql_and_errors() {
    common::for_each_backend(|test_db| async move {
        let backend = test_db.backend();
        let db = shop(test_db).await;
        if backend == common::TestBackend::Sqlite {
            let sql = db
                .orders
                .query()
                .filter(Order::CUSTOMER.then(Customer::NAME).eq("alice"))
                .to_query_string()
                .unwrap();
            assert_eq!(
                sql,
                r#"SELECT "id", "customer_id", "tenant" FROM "orders" WHERE (SELECT "rnx1"."name" FROM "customers" AS "rnx1" WHERE "rnx1"."id" = "orders"."customer_id" AND "deleted_at" IS NULL LIMIT ?) = ? AND "tenant" = ?"#
            );
            // Queries without navigations render as before.
            let plain = db.products.query().filter(Product::ID.eq(1)).to_query_string().unwrap();
            assert_eq!(
                plain,
                r#"SELECT "id", "sku", "name" FROM "products" WHERE "id" = ?"#
            );
        }

        let result = db
            .customers
            .query()
            .filter(Customer::ORDERS.then(Order::TENANT).eq("t1"))
            .to_list()
            .await;
        assert!(
            matches!(&result, Err(DataError::InvalidEntity(m)) if m.contains("needs a reference navigation")),
            "{result:?}"
        );

        // Set-based updates take navigation predicates too.
        let updated = db
            .orders
            .query()
            .filter(Order::ITEMS.any_where(OrderItem::QUANTITY.eq(0)))
            .execute_update(|s| {
                s.set(Order::TENANT, "t1");
            })
            .await
            .unwrap();
        assert_eq!(updated, 1);
    })
    .await;
}

// ---- insert_ignore and row locks ----

#[tokio::test]
async fn insert_ignore_skips_existing_rows() {
    common::for_each_backend(|test_db| async move {
        let db = shop(test_db).await;
        let inserted = db
            .products
            .insert_ignore_many(&[
                product(1, "TEA", "Changed"),
                product(3, "CUP", "Cup"),
                product(4, "POT", "Pot"),
            ])
            .await
            .unwrap();
        assert_eq!(inserted, 2);
        assert_eq!(
            db.products
                .insert_ignore(&product(3, "CUP", "Cup"))
                .await
                .unwrap(),
            0
        );
        let tea = db.products.find_no_tracking(1).await.unwrap().unwrap();
        assert_eq!(tea.name, "Green tea", "existing rows are left alone");
        assert_eq!(db.products.count().await.unwrap(), 4);
    })
    .await;
}

#[tokio::test]
async fn row_locks() {
    common::for_each_backend(|test_db| async move {
        let backend = test_db.backend();
        let db = shop(test_db).await;
        let locked = db
            .orders
            .query()
            .filter(Order::ID.eq(100))
            .for_update()
            .to_list()
            .await;
        if backend == common::TestBackend::Sqlite {
            assert!(matches!(&locked, Err(DataError::InvalidEntity(m)) if m.contains("SQLite has no row locks")), "{locked:?}");
            return;
        }
        assert_eq!(locked.unwrap().len(), 1);

        let with_include = db
            .orders
            .query()
            .include(Order::ITEMS)
            .for_update()
            .to_list()
            .await;
        assert!(matches!(with_include, Err(DataError::InvalidEntity(m)) if m.contains("include()")));

        // Two workers take different rows with SKIP LOCKED.
        let worker = || {
            let ctx = DbContext::new(db.core().pool().clone());
            ctx.set_filter_value(TenantId("t1".to_string()));
            ShopDb::new(ctx).unwrap()
        };
        let (first, second) = (worker(), worker());
        let tx1 = first.core().begin_transaction().await.unwrap();
        let taken1 = first
            .orders
            .query()
            .order_by(Order::ID)
            .for_update()
            .skip_locked()
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        let tx2 = second.core().begin_transaction().await.unwrap();
        let taken2 = second
            .orders
            .query()
            .order_by(Order::ID)
            .for_update()
            .skip_locked()
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        assert_eq!((taken1.id, taken2.id), (100, 101));
        let busy = second
            .orders
            .query()
            .filter(Order::ID.eq(100))
            .for_update()
            .no_wait()
            .to_list()
            .await;
        assert!(busy.is_err(), "row 100 is locked by the first worker");
        tx2.rollback().await.unwrap();
        tx1.rollback().await.unwrap();
    })
    .await;
}

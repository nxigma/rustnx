use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use rustnx_data::{
    ColumnDef, DataError, DataServiceCollectionExt, DatabaseHealthCheck, DbBackend, DbContext,
    DbContextOptions, DbPool, Entity, EntityState, Expr, Migration, MigrationFuture, Migrator,
    Order, QueryTrackingBehavior, Result, Row, SchemaManager, Table, col,
};
use rustnx_health_checks::{HealthChecksServiceCollectionExt, HealthChecksWebApplicationExt};
use rustnx_web::{FromServices, Results, WebApplication};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct OrderItem {
    id: i64,
    customer: String,
    total_cents: i64,
}

impl Entity for OrderItem {
    type Key = i64;
    const TABLE_NAME: &'static str = "orders";
    const KEY_COLUMN: &'static str = "id";

    fn key(&self) -> Self::Key {
        self.id
    }

    fn key_value(key: &Self::Key) -> sea_query::Value {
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

    fn from_row(row: &sqlx::any::AnyRow) -> Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            customer: row.try_get("customer")?,
            total_cents: row.try_get("total_cents")?,
        })
    }
}

struct CreateOrdersTable;

impl Migration for CreateOrdersTable {
    fn id(&self) -> &str {
        "20261203_001_create_orders"
    }

    fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            let stmt = Table::create()
                .table(col("orders"))
                .if_not_exists()
                .col(
                    ColumnDef::new(col("id"))
                        .big_integer()
                        .not_null()
                        .primary_key(),
                )
                .col(ColumnDef::new(col("customer")).string().not_null())
                .col(ColumnDef::new(col("total_cents")).big_integer().not_null())
                .take();
            schema.create_table(&stmt).await
        })
    }

    fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            let stmt = Table::drop().table(col("orders")).if_exists().take();
            schema.drop_table(&stmt).await
        })
    }
}

async fn setup_sqlite_pool() -> DbPool {
    let opts = DbContextOptions {
        connection_string: "sqlite::memory:".to_string(),
        max_connections: 1,
        min_connections: 1,
        acquire_timeout_secs: 5,
        ..Default::default()
    };
    DbPool::connect(&opts).await.unwrap()
}

#[tokio::test]
async fn migrator_applies_and_rolls_back_migrations() {
    let pool = setup_sqlite_pool().await;
    assert_eq!(pool.backend(), DbBackend::Sqlite);

    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    let applied = migrator.migrate().await.unwrap();
    assert_eq!(applied, vec!["20261203_001_create_orders"]);
    assert!(migrator.migrate().await.unwrap().is_empty());

    let rolled_back = migrator.rollback_last().await.unwrap();
    assert_eq!(rolled_back.as_deref(), Some("20261203_001_create_orders"));
    assert!(migrator.applied_migrations().await.unwrap().is_empty());
}

#[tokio::test]
async fn db_context_crud_query_and_save_changes_work_end_to_end() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    db.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "Alice".to_string(),
        total_cents: 1500,
    });
    db.set::<OrderItem>().add(&OrderItem {
        id: 2,
        customer: "Bob".to_string(),
        total_cents: 3200,
    });
    db.set::<OrderItem>().add(&OrderItem {
        id: 3,
        customer: "Charlie".to_string(),
        total_cents: 2100,
    });
    assert_eq!(db.pending_changes(), 3);

    let affected = db.save_changes().await.unwrap();
    assert_eq!(affected, 3);
    assert_eq!(db.pending_changes(), 0);

    // Query with filter + order + pagination
    let filtered = db
        .set::<OrderItem>()
        .query()
        .filter(Expr::col(col("total_cents")).gte(2000))
        .order_by("total_cents", Order::Desc)
        .take(1)
        .to_list()
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].customer, "Bob");
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 3);

    // Find, update, and remove
    let mut alice = db.set::<OrderItem>().find(1).await.unwrap().unwrap();
    alice.total_cents = 1999;
    db.set::<OrderItem>().update(&alice);
    db.set::<OrderItem>().remove_by_key(&3);
    db.save_changes().await.unwrap();

    let updated_alice = db
        .set::<OrderItem>()
        .query()
        .as_no_tracking()
        .filter(Expr::col(col("id")).eq(1))
        .first_or_default()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_alice.total_cents, 1999);
    assert!(db.set::<OrderItem>().find(3).await.unwrap().is_none());
}

#[tokio::test]
async fn save_changes_rolls_back_transaction_on_error() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    db.set::<OrderItem>().add(&OrderItem {
        id: 10,
        customer: "First".to_string(),
        total_cents: 100,
    });
    db.save_changes().await.unwrap();

    // Batch with a valid new row (id=11) + duplicate primary key (id=10)
    db.set::<OrderItem>().add(&OrderItem {
        id: 11,
        customer: "ShouldRollback".to_string(),
        total_cents: 200,
    });
    db.set::<OrderItem>().add(&OrderItem {
        id: 10,
        customer: "Duplicate".to_string(),
        total_cents: 300,
    });

    assert!(db.save_changes().await.is_err());
    // id=11 must NOT exist because the transaction rolled back
    assert!(db.set::<OrderItem>().find(11).await.unwrap().is_none());
}

#[tokio::test]
async fn web_application_resolves_scoped_db_context_and_health_check() {
    let mut builder = WebApplication::builder();
    builder.services().add_db_context(DbContextOptions {
        connection_string: "sqlite::memory:".to_string(),
        max_connections: 1,
        min_connections: 1,
        acquire_timeout_secs: 5,
        ..Default::default()
    });
    builder
        .services()
        .add_health_checks()
        .add_check_factory(|ctx| {
            let pool = ctx.get::<DbPool>()?;
            Ok(rustnx_health_checks::HealthCheckRegistration::new(
                "database",
                std::sync::Arc::new(DatabaseHealthCheck::new((*pool).clone())),
            ))
        });

    let mut app = builder.build();
    {
        let pool = app.services().get::<DbPool>().unwrap();
        let migrator = Migrator::new((*pool).clone(), vec![Box::new(CreateOrdersTable)]);
        migrator.migrate().await.unwrap();
    }

    app.map_health_checks("/health").unwrap();
    app.map_post(
        "/orders",
        |FromServices(db): FromServices<DbContext>| async move {
            db.set::<OrderItem>().add(&OrderItem {
                id: 1,
                customer: "WebUser".to_string(),
                total_cents: 4200,
            });
            db.save_changes().await.unwrap();
            Results::text(StatusCode::CREATED, "created")
        },
    )
    .unwrap();
    app.map_get(
        "/orders",
        |FromServices(db): FromServices<DbContext>| async move {
            let items = db.set::<OrderItem>().to_list().await.unwrap();
            Results::json(StatusCode::OK, &items)
        },
    )
    .unwrap();

    let health = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(health.status(), StatusCode::OK);

    let created = app
        .handle(
            Request::builder()
                .method(Method::POST)
                .uri("/orders")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let list_res = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/orders")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(list_res.status(), StatusCode::OK);
    let body = list_res.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json[0]["customer"], "WebUser");
}

#[tokio::test]
async fn sql_file_migrator_from_dir_status_migrate_and_rollback() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rustnx_data_mig_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();

    let (up, down) = rustnx_data::scaffold_sql_migration(&dir, "CreateUsers").unwrap();
    std::fs::write(
        &up,
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
    )
    .unwrap();
    std::fs::write(&down, "DROP TABLE users;").unwrap();

    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::from_dir(pool.clone(), &dir).unwrap();

    let before = migrator.status().await.unwrap();
    assert_eq!(before.len(), 1);
    assert!(!before[0].applied);

    let applied = migrator.migrate().await.unwrap();
    assert_eq!(applied.len(), 1);

    let after = migrator.status().await.unwrap();
    assert!(after[0].applied);

    migrator.rollback_last().await.unwrap();
    assert!(!migrator.status().await.unwrap()[0].applied);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn as_no_tracking_and_find_no_tracking_do_not_attach_entities_to_change_tracker() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let seed = DbContext::new(pool.clone());
    seed.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "Alice".to_string(),
        total_cents: 1000,
    });
    seed.set::<OrderItem>().add(&OrderItem {
        id: 2,
        customer: "Bob".to_string(),
        total_cents: 2000,
    });
    seed.save_changes().await.unwrap();

    let db = DbContext::new(pool.clone());
    assert_eq!(db.tracked_count(), 0);

    // DbSet::as_no_tracking() and DbQuery::as_no_tracking() leave ChangeTracker empty.
    let list = db
        .set::<OrderItem>()
        .as_no_tracking()
        .to_list()
        .await
        .unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(db.tracked_count(), 0);
    assert_eq!(db.state_of::<OrderItem>(&1), None);
    assert_eq!(db.state_of::<OrderItem>(&2), None);

    // DbSet::find_no_tracking() also leaves ChangeTracker empty.
    let found = db
        .set::<OrderItem>()
        .find_no_tracking(1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.customer, "Alice");
    assert_eq!(db.tracked_count(), 0);
    assert_eq!(db.state_of::<OrderItem>(&1), None);

    // Tracked query / find() attaches entities as Unchanged.
    let tracked = db.set::<OrderItem>().find(1).await.unwrap().unwrap();
    assert_eq!(tracked.id, 1);
    assert_eq!(db.tracked_count(), 1);
    assert_eq!(db.state_of::<OrderItem>(&1), Some(EntityState::Unchanged));
}

#[tokio::test]
async fn query_tracking_behavior_no_tracking_disables_default_tracking_and_as_tracking_overrides() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let seed = DbContext::new(pool.clone());
    seed.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "Alice".to_string(),
        total_cents: 1000,
    });
    seed.save_changes().await.unwrap();

    // Direct DbContext configured with NoTracking
    let db = DbContext::new(pool.clone())
        .with_query_tracking_behavior(QueryTrackingBehavior::NoTracking);
    assert_eq!(
        db.query_tracking_behavior(),
        QueryTrackingBehavior::NoTracking
    );

    let items = db.set::<OrderItem>().to_list().await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(db.tracked_count(), 0);

    assert!(db.set::<OrderItem>().find(1).await.unwrap().is_some());
    assert_eq!(db.tracked_count(), 0);

    // .as_tracking() overrides context-level NoTracking per query
    let tracked = db.set::<OrderItem>().as_tracking().to_list().await.unwrap();
    assert_eq!(tracked.len(), 1);
    assert_eq!(db.tracked_count(), 1);
    assert_eq!(db.state_of::<OrderItem>(&1), Some(EntityState::Unchanged));
}

#[tokio::test]
async fn di_applies_db_context_options_query_tracking_behavior() {
    let mut builder = WebApplication::builder();
    builder.services().add_db_context(
        DbContextOptions {
            connection_string: "sqlite::memory:".to_string(),
            max_connections: 1,
            min_connections: 1,
            acquire_timeout_secs: 5,
            ..Default::default()
        }
        .with_query_tracking_behavior(QueryTrackingBehavior::NoTracking),
    );

    let mut app = builder.build();
    {
        let pool = app.services().get::<DbPool>().unwrap();
        let migrator = Migrator::new((*pool).clone(), vec![Box::new(CreateOrdersTable)]);
        migrator.migrate().await.unwrap();

        let seed = DbContext::new((*pool).clone());
        seed.set::<OrderItem>().add(&OrderItem {
            id: 7,
            customer: "DIUser".to_string(),
            total_cents: 500,
        });
        seed.save_changes().await.unwrap();
    }

    app.map_get(
        "/orders",
        |FromServices(db): FromServices<DbContext>| async move {
            let items = db.set::<OrderItem>().to_list().await.unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(
                db.query_tracking_behavior(),
                QueryTrackingBehavior::NoTracking
            );
            assert_eq!(db.tracked_count(), 0);

            let tracked = db.set::<OrderItem>().as_tracking().to_list().await.unwrap();
            assert_eq!(tracked.len(), 1);
            assert_eq!(db.tracked_count(), 1);
            Results::ok()
        },
    )
    .unwrap();

    let res = app
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("/orders")
                .body(Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[test]
fn query_tracking_behavior_deserializes_snake_and_pascal_case() {
    let snake_no: QueryTrackingBehavior = serde_json::from_str(r#""no_tracking""#).unwrap();
    let pascal_no: QueryTrackingBehavior = serde_json::from_str(r#""NoTracking""#).unwrap();
    let snake_all: QueryTrackingBehavior = serde_json::from_str(r#""track_all""#).unwrap();
    let pascal_all: QueryTrackingBehavior = serde_json::from_str(r#""TrackAll""#).unwrap();

    assert_eq!(snake_no, QueryTrackingBehavior::NoTracking);
    assert_eq!(pascal_no, QueryTrackingBehavior::NoTracking);
    assert_eq!(snake_all, QueryTrackingBehavior::TrackAll);
    assert_eq!(pascal_all, QueryTrackingBehavior::TrackAll);
}

#[tokio::test]
async fn explicit_transaction_and_savepoints_support_reads_and_partial_rollback() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    let tx = db.begin_transaction().await.unwrap();
    assert!(db.has_active_transaction());

    // Double begin_transaction is rejected (EF Core-style).
    assert!(matches!(
        db.begin_transaction().await,
        Err(DataError::Transaction(_))
    ));

    // Invalid savepoint names are rejected safely.
    assert!(matches!(
        tx.create_savepoint("bad; DROP TABLE orders").await,
        Err(DataError::Transaction(_))
    ));

    db.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "OuterRow".to_string(),
        total_cents: 1000,
    });
    db.save_changes().await.unwrap();

    // Uncommitted writes are visible to queries on the same DbContext (even with max_connections=1).
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 1);

    tx.create_savepoint("before_risky").await.unwrap();
    db.set::<OrderItem>().add(&OrderItem {
        id: 2,
        customer: "RiskyRow".to_string(),
        total_cents: 2000,
    });
    db.save_changes().await.unwrap();
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 2);

    tx.rollback_to_savepoint("before_risky").await.unwrap();
    tx.release_savepoint("before_risky").await.unwrap();
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 1);

    tx.commit().await.unwrap();
    assert!(!db.has_active_transaction());

    let verify = DbContext::new(pool);
    assert_eq!(verify.set::<OrderItem>().count().await.unwrap(), 1);
    assert!(verify.set::<OrderItem>().find(1).await.unwrap().is_some());
    assert!(verify.set::<OrderItem>().find(2).await.unwrap().is_none());
}

#[tokio::test]
async fn dropping_db_transaction_without_commit_rolls_back_and_clears_active_state() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    {
        let _tx = db.begin_transaction().await.unwrap();
        db.set::<OrderItem>().add(&OrderItem {
            id: 5,
            customer: "Dropped".to_string(),
            total_cents: 500,
        });
        db.save_changes().await.unwrap();
        assert!(db.has_active_transaction());
    }

    // Yield briefly so the background Drop rollback finishes before querying on the 1-conn pool.
    tokio::task::yield_now().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert!(!db.has_active_transaction());
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 0);
}

#[tokio::test]
async fn auto_savepoints_preserve_earlier_writes_when_later_save_changes_fails() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    assert!(db.auto_savepoints_enabled());

    let tx = db.begin_transaction().await.unwrap();
    db.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "First".to_string(),
        total_cents: 100,
    });
    db.save_changes().await.unwrap();

    // Second batch inserts id=2 then fails on duplicate id=1; auto-savepoint rolls back id=2 only.
    db.set::<OrderItem>().add(&OrderItem {
        id: 2,
        customer: "SecondValid".to_string(),
        total_cents: 200,
    });
    db.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "Duplicate".to_string(),
        total_cents: 300,
    });
    assert!(db.save_changes().await.is_err());

    tx.commit().await.unwrap();

    let verify = DbContext::new(pool);
    assert_eq!(verify.set::<OrderItem>().count().await.unwrap(), 1);
    assert!(verify.set::<OrderItem>().find(1).await.unwrap().is_some());
    assert!(verify.set::<OrderItem>().find(2).await.unwrap().is_none());
}

#[tokio::test]
async fn nested_unit_of_work_rolls_back_inner_savepoint_and_tracker_while_outer_commits() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    db.unit_of_work(|uow| async move {
        uow.set::<OrderItem>().add(&OrderItem {
            id: 1,
            customer: "OuterBefore".to_string(),
            total_cents: 1000,
        });
        uow.save_changes().await?;

        // Inner UoW adds both to DB (via save_changes) and leaves a pending item, then fails.
        let inner_res: Result<()> = uow
            .unit_of_work(|inner| async move {
                inner.set::<OrderItem>().add(&OrderItem {
                    id: 2,
                    customer: "InnerSavedThenRolledBack".to_string(),
                    total_cents: 2000,
                });
                inner.save_changes().await?;

                inner.set::<OrderItem>().add(&OrderItem {
                    id: 3,
                    customer: "InnerPending".to_string(),
                    total_cents: 3000,
                });
                Err(DataError::Transaction("inner failed".to_string()))
            })
            .await;
        assert!(inner_res.is_err());

        // Inner tracker additions (id=2 and id=3) must be reverted cleanly.
        assert_eq!(uow.state_of::<OrderItem>(&1), Some(EntityState::Unchanged));
        assert_eq!(uow.state_of::<OrderItem>(&2), None);
        assert_eq!(uow.state_of::<OrderItem>(&3), None);
        assert_eq!(uow.pending_changes(), 0);

        uow.set::<OrderItem>().add(&OrderItem {
            id: 4,
            customer: "OuterAfter".to_string(),
            total_cents: 4000,
        });
        Ok::<_, DataError>(())
    })
    .await
    .unwrap();

    assert!(!db.has_active_transaction());
    let verify = DbContext::new(pool);
    assert_eq!(verify.set::<OrderItem>().count().await.unwrap(), 2);
    assert!(verify.set::<OrderItem>().find(1).await.unwrap().is_some());
    assert!(verify.set::<OrderItem>().find(2).await.unwrap().is_none());
    assert!(verify.set::<OrderItem>().find(3).await.unwrap().is_none());
    assert!(verify.set::<OrderItem>().find(4).await.unwrap().is_some());
}

#[tokio::test]
async fn nested_unit_of_work_outer_failure_rolls_back_inner_committed_savepoint() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    let res: Result<()> = db
        .unit_of_work(|uow| async move {
            uow.unit_of_work(|inner| async move {
                inner.set::<OrderItem>().add(&OrderItem {
                    id: 10,
                    customer: "InnerOk".to_string(),
                    total_cents: 1000,
                });
                Ok::<_, DataError>(())
            })
            .await?;

            // Inner succeeded (released savepoint), but outer aborts everything.
            assert_eq!(uow.set::<OrderItem>().count().await?, 1);
            Err(DataError::Transaction("outer aborted".to_string()))
        })
        .await;
    assert!(res.is_err());
    assert_eq!(db.tracked_count(), 0);
    assert!(!db.has_active_transaction());

    let verify = DbContext::new(pool);
    assert_eq!(verify.set::<OrderItem>().count().await.unwrap(), 0);
}

#[tokio::test]
async fn unit_of_work_new_commits_independently_when_outer_rolls_back() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rustnx_data_uow_new_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("uow.db");
    let conn = format!("sqlite://{}?mode=rwc", db_path.display());

    let pool = DbPool::connect(&DbContextOptions {
        connection_string: conn,
        max_connections: 4,
        min_connections: 1,
        acquire_timeout_secs: 5,
        ..Default::default()
    })
    .await
    .unwrap();
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    let res: Result<()> = db
        .unit_of_work(|uow| async move {
            uow.set::<OrderItem>().add(&OrderItem {
                id: 1,
                customer: "OuterRolledBack".to_string(),
                total_cents: 100,
            });

            // RequiresNew commits on its own isolated DbContext + transaction.
            uow.unit_of_work_new(|audit_db| async move {
                audit_db.set::<OrderItem>().add(&OrderItem {
                    id: 99,
                    customer: "AuditPersisted".to_string(),
                    total_cents: 0,
                });
                Ok::<_, DataError>(())
            })
            .await?;

            uow.save_changes().await?;
            Err(DataError::Transaction("outer rolled back".to_string()))
        })
        .await;
    assert!(res.is_err());

    let verify = DbContext::new(pool);
    assert!(verify.set::<OrderItem>().find(1).await.unwrap().is_none());
    assert!(verify.set::<OrderItem>().find(99).await.unwrap().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn nested_unit_of_work_failed_savepoint_rollback_poisons_outer_transaction() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
    migrator.migrate().await.unwrap();

    let db = DbContext::new(pool.clone());
    let outer_res: Result<()> = db
        .unit_of_work(|uow| async move {
            uow.set::<OrderItem>().add(&OrderItem {
                id: 1,
                customer: "OuterBeforePoison".to_string(),
                total_cents: 1000,
            });
            uow.save_changes().await?;

            // Nested unit_of_work creates `rustnx_uow_2` (after `rustnx_auto_sp_1`).
            // Prematurely releasing `rustnx_uow_2` forces `ROLLBACK TO SAVEPOINT rustnx_uow_2`
            // in abort_uow_scope to fail, poisoning the outer transaction.
            let inner_res: Result<()> = uow
                .unit_of_work(|inner| async move {
                    inner.set::<OrderItem>().add(&OrderItem {
                        id: 2,
                        customer: "InnerBeforePoison".to_string(),
                        total_cents: 2000,
                    });
                    inner.save_changes().await?;
                    inner.execute_raw("RELEASE SAVEPOINT rustnx_uow_2").await?;
                    Err(DataError::Transaction("inner boom".to_string()))
                })
                .await;
            assert!(inner_res.is_err());

            match uow.execute_raw("SELECT 1").await {
                Err(DataError::Transaction(msg)) => assert!(
                    msg.contains("poisoned"),
                    "expected poisoned error message, got: {msg}"
                ),
                other => panic!("expected poisoned Transaction error, got: {other:?}"),
            }

            // Even if outer ignores the inner error and returns Ok(()), commit must refuse.
            Ok(())
        })
        .await;

    match outer_res {
        Err(DataError::Transaction(msg)) => assert!(
            msg.contains("poisoned"),
            "expected poisoned outer error message, got: {msg}"
        ),
        other => panic!("expected poisoned outer Transaction error, got: {other:?}"),
    }

    assert!(!db.has_active_transaction());
    let verify = DbContext::new(pool);
    assert_eq!(verify.set::<OrderItem>().count().await.unwrap(), 0);
}

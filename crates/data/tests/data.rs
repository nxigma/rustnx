mod common;

use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use rustnx_data::{
    Column, ColumnDef, DataError, DataServiceCollectionExt, DatabaseHealthCheck, DbContext,
    DbContextOptions, DbPool, Entity, EntityState, Expr, Migration, MigrationFuture, Migrator,
    Order, QueryTrackingBehavior, Result, SchemaManager, Table, col,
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

    fn from_row(row: &rustnx_data::DbRow) -> Result<Self> {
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

#[cfg(feature = "sqlite")]
async fn setup_sqlite_pool() -> DbPool {
    let opts = {
        let mut options = DbContextOptions::default();
        options.connection_string = "sqlite::memory:".to_string();
        options.max_connections = 1;
        options.min_connections = 1;
        options.acquire_timeout_secs = 5;
        options
    };
    DbPool::connect(&opts).await.unwrap()
}

#[tokio::test]
async fn migrator_applies_and_rolls_back_migrations() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        assert_eq!(pool.backend(), test_db.backend().as_db_backend());

        let migrator = Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)]);
        let applied = migrator.migrate().await.unwrap();
        assert_eq!(applied, vec!["20261203_001_create_orders"]);
        assert!(migrator.migrate().await.unwrap().is_empty());

        let rolled_back = migrator.rollback_last().await.unwrap();
        assert_eq!(rolled_back.as_deref(), Some("20261203_001_create_orders"));
        assert!(migrator.applied_migrations().await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn db_context_crud_query_and_save_changes_work_end_to_end() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
            .filter(Expr::col(col("total_cents")).gte(2000_i64))
            .order_by_desc(Column::<OrderItem, i64>::new("total_cents"))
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
            .filter(Expr::col(col("id")).eq(1_i64))
            .first_or_default()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_alice.total_cents, 1999);
        assert!(db.set::<OrderItem>().find(3).await.unwrap().is_none());
    })
    .await;
}

#[tokio::test]
async fn save_changes_rolls_back_transaction_on_error() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn web_application_resolves_scoped_db_context_and_health_check() {
    common::for_each_backend(|test_db| async move {
        let conn = test_db.connection_string().to_string();
        let mut builder = WebApplication::builder();
        builder
            .services()
            .add_db_context::<DbContext>(move |options| {
                options.connection_string = conn.clone();
                options.max_connections = 1;
                options.min_connections = 1;
                options.acquire_timeout_secs = 5;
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
    })
    .await;
}

#[tokio::test]
async fn sql_file_migrator_from_dir_status_migrate_and_rollback() {
    common::for_each_backend(|test_db| async move {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("rustnx_data_mig_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        let (up, down) = rustnx_data::scaffold_sql_migration(&dir, "CreateUsers").unwrap();
        std::fs::write(
            &up,
            "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL);",
        )
        .unwrap();
        std::fs::write(&down, "DROP TABLE users;").unwrap();

        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn as_no_tracking_and_find_no_tracking_do_not_attach_entities_to_change_tracker() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn query_tracking_behavior_no_tracking_disables_default_tracking_and_as_tracking_overrides() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn di_applies_db_context_options_query_tracking_behavior() {
    common::for_each_backend(|test_db| async move {
        let conn = test_db.connection_string().to_string();
        let mut builder = WebApplication::builder();
        builder.services().add_db_context::<()>(move |options| {
            options.connection_string = conn.clone();
            options.max_connections = 1;
            options.min_connections = 1;
            options.acquire_timeout_secs = 5;
            options.query_tracking_behavior = QueryTrackingBehavior::NoTracking;
        });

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
    })
    .await;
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
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn dropping_db_transaction_without_commit_rolls_back_and_clears_active_state() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert!(!db.has_active_transaction());
        assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn auto_savepoints_preserve_earlier_writes_when_later_save_changes_fails() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn nested_unit_of_work_rolls_back_inner_savepoint_and_tracker_while_outer_commits() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn nested_unit_of_work_outer_failure_rolls_back_inner_committed_savepoint() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[tokio::test]
async fn unit_of_work_new_commits_independently_when_outer_rolls_back() {
    common::for_each_backend(|test_db| async move {
        let (pool, cleanup_dir) = if test_db.backend() == common::TestBackend::Sqlite {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("rustnx_data_uow_new_{nanos}"));
            std::fs::create_dir_all(&dir).unwrap();
            let db_path = dir.join("uow.db");
            let conn = format!("sqlite://{}?mode=rwc", db_path.display());

            let pool = DbPool::connect(&{
                let mut options = DbContextOptions::default();
                options.connection_string = conn;
                options.max_connections = 4;
                options.min_connections = 1;
                options.acquire_timeout_secs = 5;
                options
            })
            .await
            .unwrap();
            (pool, Some(dir))
        } else {
            let mut options = test_db.options();
            options.max_connections = 4;
            options.min_connections = 1;
            options.acquire_timeout_secs = 5;
            (DbPool::connect(&options).await.unwrap(), None)
        };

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

        if let Some(dir) = cleanup_dir {
            let _ = std::fs::remove_dir_all(&dir);
        }
    })
    .await;
}

#[tokio::test]
async fn nested_unit_of_work_failed_savepoint_rollback_poisons_outer_transaction() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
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
    })
    .await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_rolls_back_partial_migration_atomically_and_allows_retry() {
    struct PartialMigration {
        should_fail: bool,
    }

    impl Migration for PartialMigration {
        fn id(&self) -> &str {
            "20261207_002_create_partial_items"
        }

        fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema
                    .execute(
                        "CREATE TABLE partial_items (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
                    )
                    .await?;
                schema
                    .execute("INSERT INTO orders (id, customer, total_cents) VALUES (901, 'Partial', 50)")
                    .await?;
                if self.should_fail {
                    return Err(DataError::Migration(
                        "simulated mid-migration failure".into(),
                    ));
                }
                Ok(())
            })
        }

        fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema.execute("DROP TABLE IF EXISTS partial_items").await?;
                Ok(())
            })
        }
    }

    let pool = setup_sqlite_pool().await;
    let failing = Migrator::new(
        pool.clone(),
        vec![
            Box::new(CreateOrdersTable),
            Box::new(PartialMigration { should_fail: true }),
        ],
    );
    let err = failing.migrate().await.unwrap_err();
    assert!(matches!(err, DataError::Migration(_)));

    // First migration succeeded, failed second migration rolled back completely.
    assert_eq!(
        failing.applied_migrations().await.unwrap(),
        vec!["20261203_001_create_orders"]
    );
    let db = DbContext::new(pool.clone());
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 0);
    assert!(
        pool.execute_raw("SELECT COUNT(*) FROM partial_items")
            .await
            .is_err()
    );

    // Retrying with the fixed migration succeeds cleanly without manual cleanup.
    let fixed = Migrator::new(
        pool.clone(),
        vec![
            Box::new(CreateOrdersTable),
            Box::new(PartialMigration { should_fail: false }),
        ],
    );
    let newly_applied = fixed.migrate().await.unwrap();
    assert_eq!(newly_applied, vec!["20261207_002_create_partial_items"]);
    assert_eq!(
        fixed.applied_migrations().await.unwrap(),
        vec![
            "20261203_001_create_orders",
            "20261207_002_create_partial_items"
        ]
    );
    assert_eq!(db.set::<OrderItem>().count().await.unwrap(), 1);
    assert!(
        pool.execute_raw("SELECT COUNT(*) FROM partial_items")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn migrator_rollback_last_is_scoped_to_its_module_in_a_shared_history() {
    fn module(pool: &DbPool, ids: &[&str]) -> Migrator {
        let migrations = ids
            .iter()
            .map(|id| {
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    *id,
                    format!("CREATE TABLE t_{id} (id BIGINT PRIMARY KEY);"),
                    Some(&format!("DROP TABLE t_{id};")),
                )) as Box<dyn Migration>
            })
            .collect();
        Migrator::new(pool.clone(), migrations)
    }

    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        let a = module(&pool, &["a_001", "a_002"]).with_allow_missing_applied(true);
        let b = module(&pool, &["b_001"]).with_allow_missing_applied(true);
        a.migrate().await.unwrap();
        b.migrate().await.unwrap();

        // Without the option, a record of another module still fails closed.
        match module(&pool, &["a_001", "a_002"]).rollback_last().await {
            Err(DataError::Migration(msg)) => {
                assert!(msg.contains("'b_001' not found in migrator"), "{msg}")
            }
            other => panic!("expected unregistered migration error, got: {other:?}"),
        }
        assert_eq!(
            a.applied_migrations().await.unwrap(),
            ["a_001", "a_002", "b_001"]
        );

        // `b_001` is the latest record, but module A rolls back its own latest migration.
        assert_eq!(a.rollback_last().await.unwrap().as_deref(), Some("a_002"));
        assert_eq!(a.applied_migrations().await.unwrap(), ["a_001", "b_001"]);
        let db = DbContext::new(pool.clone());
        assert!(db.execute_raw("DELETE FROM t_a_002").await.is_err());
        db.execute_raw("DELETE FROM t_b_001").await.unwrap();

        assert_eq!(a.rollback_last().await.unwrap().as_deref(), Some("a_001"));
        assert_eq!(a.rollback_last().await.unwrap(), None);
        assert_eq!(b.applied_migrations().await.unwrap(), ["b_001"]);
        assert_eq!(b.rollback_last().await.unwrap().as_deref(), Some("b_001"));
    })
    .await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_rollback_last_is_atomic_when_down_fails_midway() {
    struct FailingDownMigration;

    impl Migration for FailingDownMigration {
        fn id(&self) -> &str {
            "20261207_002_failing_down"
        }

        fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema
                    .execute("CREATE TABLE rollback_guard (id INTEGER PRIMARY KEY)")
                    .await?;
                Ok(())
            })
        }

        fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema.execute("DROP TABLE rollback_guard").await?;
                Err(DataError::Migration("simulated down failure".into()))
            })
        }
    }

    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(
        pool.clone(),
        vec![Box::new(CreateOrdersTable), Box::new(FailingDownMigration)],
    );
    migrator.migrate().await.unwrap();

    let err = migrator.rollback_last().await.unwrap_err();
    assert!(matches!(err, DataError::Migration(_)));

    // Both the dropped table and history row must be preserved atomically.
    assert!(
        pool.execute_raw("SELECT COUNT(*) FROM rollback_guard")
            .await
            .is_ok()
    );
    assert_eq!(
        migrator.applied_migrations().await.unwrap(),
        vec!["20261203_001_create_orders", "20261207_002_failing_down"]
    );
}

#[tokio::test]
async fn migrator_serializes_concurrent_replicas_with_lock() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct CountingSlowMigration {
        executions: Arc<AtomicUsize>,
    }

    impl Migration for CountingSlowMigration {
        fn id(&self) -> &str {
            "20261207_001_create_replicas_table"
        }

        fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                self.executions.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(150)).await;
                schema
                    .execute("CREATE TABLE replica_items (id BIGINT PRIMARY KEY)")
                    .await?;
                Ok(())
            })
        }

        fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema.execute("DROP TABLE IF EXISTS replica_items").await?;
                Ok(())
            })
        }
    }

    common::for_each_backend(|test_db| async move {
        let (pool_a, pool_b, cleanup_dir) = if test_db.backend() == common::TestBackend::Sqlite {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("rustnx_data_mig_lock_{nanos}"));
            std::fs::create_dir_all(&dir).unwrap();
            let conn = format!("sqlite://{}?mode=rwc", dir.join("mig.db").display());

            let opts = {
                let mut options = DbContextOptions::default();
                options.connection_string = conn;
                options.max_connections = 4;
                options.min_connections = 1;
                options.acquire_timeout_secs = 5;
                options
            };
            (
                DbPool::connect(&opts).await.unwrap(),
                DbPool::connect(&opts).await.unwrap(),
                Some(dir),
            )
        } else {
            let mut opts = test_db.options();
            opts.max_connections = 4;
            opts.min_connections = 1;
            opts.acquire_timeout_secs = 5;
            (
                DbPool::connect(&opts).await.unwrap(),
                DbPool::connect(&opts).await.unwrap(),
                None,
            )
        };

        let executions = Arc::new(AtomicUsize::new(0));
        let migrator_a = Migrator::new(
            pool_a,
            vec![Box::new(CountingSlowMigration {
                executions: Arc::clone(&executions),
            })],
        )
        .with_lock_timeout(Duration::from_secs(5));
        let migrator_b = Migrator::new(
            pool_b,
            vec![Box::new(CountingSlowMigration {
                executions: Arc::clone(&executions),
            })],
        )
        .with_lock_timeout(Duration::from_secs(5));

        let (res_a, res_b) = tokio::join!(migrator_a.migrate(), migrator_b.migrate());
        let applied_a = res_a.unwrap();
        let applied_b = res_b.unwrap();

        assert_eq!(executions.load(Ordering::SeqCst), 1);
        let mut all_applied = [applied_a.len(), applied_b.len()];
        all_applied.sort();
        assert_eq!(all_applied, [0, 1]);

        if let Some(dir) = cleanup_dir {
            let _ = std::fs::remove_dir_all(&dir);
        }
    })
    .await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_returns_timeout_error_when_migration_lock_is_held() {
    use sqlx::Executor;
    use std::time::Duration;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rustnx_data_mig_timeout_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let conn = format!("sqlite://{}?mode=rwc", dir.join("lock.db").display());

    let opts = {
        let mut options = DbContextOptions::default();
        options.connection_string = conn;
        options.max_connections = 1;
        options.min_connections = 1;
        options.acquire_timeout_secs = 5;
        options
    };
    let pool1 = DbPool::connect(&opts).await.unwrap();
    let pool2 = DbPool::connect(&opts).await.unwrap();
    pool2.execute_raw("PRAGMA busy_timeout = 50").await.unwrap();

    let mut holder = pool1.as_sqlite().unwrap().acquire().await.unwrap();
    (&mut *holder).execute("BEGIN IMMEDIATE").await.unwrap();

    let migrator = Migrator::new(pool2, vec![Box::new(CreateOrdersTable)])
        .with_lock_timeout(Duration::from_millis(150));
    match migrator.migrate().await {
        Err(DataError::Migration(msg)) => assert!(
            msg.contains("timed out"),
            "expected lock timeout error, got: {msg}"
        ),
        other => panic!("expected DataError::Migration timeout, got: {other:?}"),
    }

    (&mut *holder).execute("ROLLBACK").await.unwrap();
    drop(holder);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrator_records_checksum_and_audit_metadata_and_rejects_tampered_sql() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        let initial = Migrator::new(
            pool.clone(),
            vec![Box::new(rustnx_data::SqlFileMigration::embedded(
                "20261207_001_items",
                "CREATE TABLE audit_items (id BIGINT PRIMARY KEY);",
                Some("DROP TABLE audit_items;"),
            ))],
        );
        assert_eq!(initial.migrate().await.unwrap(), vec!["20261207_001_items"]);

        let records = initial.applied_migration_records().await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "20261207_001_items");
        assert_eq!(records[0].checksum.len(), 64);
        assert!(records[0].applied_at > 0);
        assert!(records[0].execution_ms >= 0);

        // Modifying already-applied SQL must be rejected when checksum verification is enabled.
        let tampered = Migrator::new(
            pool.clone(),
            vec![Box::new(rustnx_data::SqlFileMigration::embedded(
                "20261207_001_items",
                "CREATE TABLE audit_items (id BIGINT PRIMARY KEY, extra VARCHAR(255));",
                Some("DROP TABLE audit_items;"),
            ))],
        );
        match tampered.migrate().await {
            Err(DataError::Migration(msg)) => assert!(
                msg.contains("checksum mismatch"),
                "expected checksum mismatch error, got: {msg}"
            ),
            other => panic!("expected checksum mismatch Migration error, got: {other:?}"),
        }

        let bypassed = Migrator::new(
            pool,
            vec![Box::new(rustnx_data::SqlFileMigration::embedded(
                "20261207_001_items",
                "CREATE TABLE audit_items (id BIGINT PRIMARY KEY, extra VARCHAR(255));",
                Some("DROP TABLE audit_items;"),
            ))],
        )
        .with_verify_checksums(false);
        assert!(bypassed.migrate().await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn migrator_upgrades_legacy_history_table_without_breaking_existing_rows() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        for sql in [
            "CREATE TABLE __rustnx_migrations (id VARCHAR(255) NOT NULL PRIMARY KEY)",
            "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer VARCHAR(255) NOT NULL, total_cents BIGINT NOT NULL)",
            "INSERT INTO __rustnx_migrations (id) VALUES ('20261203_001_create_orders')",
        ] {
            pool.execute_raw(sql).await.unwrap();
        }

        let migrator = Migrator::new(
            pool.clone(),
            vec![
                Box::new(CreateOrdersTable),
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "20261207_002_notes",
                    "CREATE TABLE notes (id BIGINT PRIMARY KEY, body VARCHAR(255) NOT NULL);",
                    Some("DROP TABLE notes;"),
                )),
            ],
        );
        let newly_applied = migrator.migrate().await.unwrap();
        assert_eq!(newly_applied, vec!["20261207_002_notes"]);

        let records = migrator.applied_migration_records().await.unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].id, "20261203_001_create_orders");
        assert_eq!(records[0].checksum, "");
        assert_eq!(records[0].applied_at, 0);
        assert_eq!(records[0].execution_ms, 0);
        assert_eq!(records[1].id, "20261207_002_notes");
        assert_eq!(records[1].checksum.len(), 64);
        assert!(records[1].applied_at > 0);
    })
    .await;
}

#[tokio::test]
async fn migrator_rejects_duplicate_invalid_missing_and_out_of_order_migrations() {
    common::for_each_backend(|test_db| async move {
        // 1. Duplicate IDs rejected.
        let pool = test_db.pool().await;
        let dup = Migrator::new(
            pool.clone(),
            vec![Box::new(CreateOrdersTable), Box::new(CreateOrdersTable)],
        );
        match dup.migrate().await {
            Err(DataError::Migration(msg)) => assert!(msg.contains("duplicate migration id")),
            other => panic!("expected duplicate id error, got: {other:?}"),
        }

        // 2. Empty / whitespace / overly long IDs rejected.
        for bad_id in ["", " 001_padded", "x".repeat(256).as_str()] {
            let invalid = Migrator::new(
                pool.clone(),
                vec![Box::new(rustnx_data::SqlFileMigration::embedded(
                    bad_id,
                    "SELECT 1;",
                    None,
                ))],
            );
            match invalid.migrate().await {
                Err(DataError::Migration(msg)) => assert!(msg.contains("invalid migration id")),
                other => panic!("expected invalid id error for {bad_id:?}, got: {other:?}"),
            }
        }

        // 3. Missing applied migration rejected unless explicitly overridden.
        let seed = Migrator::new(
            pool.clone(),
            vec![
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "001_first",
                    "CREATE TABLE t1 (id BIGINT PRIMARY KEY);",
                    None,
                )),
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "003_third",
                    "CREATE TABLE t3 (id BIGINT PRIMARY KEY);",
                    None,
                )),
            ],
        );
        seed.migrate().await.unwrap();

        let missing_first = Migrator::new(
            pool.clone(),
            vec![Box::new(rustnx_data::SqlFileMigration::embedded(
                "003_third",
                "CREATE TABLE t3 (id BIGINT PRIMARY KEY);",
                None,
            ))],
        );
        match missing_first.migrate().await {
            Err(DataError::Migration(msg)) => assert!(msg.contains("missing from migrator")),
            other => panic!("expected missing migration error, got: {other:?}"),
        }

        let allowed_missing = Migrator::new(
            pool.clone(),
            vec![Box::new(rustnx_data::SqlFileMigration::embedded(
                "003_third",
                "CREATE TABLE t3 (id BIGINT PRIMARY KEY);",
                None,
            ))],
        )
        .with_allow_missing_applied(true);
        assert!(allowed_missing.migrate().await.unwrap().is_empty());

        // 4. Out-of-order pending migration (002 inserted before already-applied 003) rejected by default.
        let out_of_order = Migrator::new(
            pool.clone(),
            vec![
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "001_first",
                    "CREATE TABLE t1 (id BIGINT PRIMARY KEY);",
                    None,
                )),
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "002_second",
                    "CREATE TABLE t2 (id BIGINT PRIMARY KEY);",
                    None,
                )),
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "003_third",
                    "CREATE TABLE t3 (id BIGINT PRIMARY KEY);",
                    None,
                )),
            ],
        );
        match out_of_order.migrate().await {
            Err(DataError::Migration(msg)) => {
                assert!(msg.contains("out-of-order pending migration"))
            }
            other => panic!("expected out-of-order error, got: {other:?}"),
        }

        let allowed_out_of_order = Migrator::new(
            pool,
            vec![
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "001_first",
                    "CREATE TABLE t1 (id BIGINT PRIMARY KEY);",
                    None,
                )),
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "002_second",
                    "CREATE TABLE t2 (id BIGINT PRIMARY KEY);",
                    None,
                )),
                Box::new(rustnx_data::SqlFileMigration::embedded(
                    "003_third",
                    "CREATE TABLE t3 (id BIGINT PRIMARY KEY);",
                    None,
                )),
            ],
        )
        .with_allow_out_of_order(true);
        assert_eq!(
            allowed_out_of_order.migrate().await.unwrap(),
            vec!["002_second"]
        );
    })
    .await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_from_dir_rejects_orphaned_down_sql() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rustnx_data_orphan_down_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("20261207_001_orphan.down.sql"), "DROP TABLE foo;").unwrap();

    let pool = setup_sqlite_pool().await;
    match Migrator::from_dir(pool, &dir) {
        Err(DataError::Migration(msg)) => assert!(msg.contains("orphaned down migration")),
        Ok(_) => panic!("expected orphaned down migration error, got Ok"),
        Err(other) => panic!("expected Migration error, got: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_status_detailed_and_plan_migrate_report_states_and_dry_run() {
    use rustnx_data::{MigrationState, SqlFileMigration};

    let pool = setup_sqlite_pool().await;
    let mig_one = || {
        SqlFileMigration::embedded(
            "001_items",
            "CREATE TABLE detailed_items (id INTEGER PRIMARY KEY);",
            Some("DROP TABLE detailed_items;"),
        )
    };
    let mig_two = || {
        SqlFileMigration::embedded(
            "002_tags",
            "CREATE TABLE detailed_tags (id INTEGER PRIMARY KEY);",
            Some("DROP TABLE detailed_tags;"),
        )
    };

    // Dry-run plans both pending migrations without executing DDL.
    let initial = Migrator::new(pool.clone(), vec![Box::new(mig_one()), Box::new(mig_two())]);
    assert_eq!(
        initial.plan_migrate().await.unwrap(),
        vec!["001_items", "002_tags"]
    );
    assert!(
        pool.execute_raw("SELECT COUNT(*) FROM detailed_items")
            .await
            .is_err()
    );

    let before = initial.status_detailed().await.unwrap();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].state, MigrationState::Pending);
    assert_eq!(before[1].state, MigrationState::Pending);
    assert_eq!(before[0].applied_at, None);

    // Apply only 001_items first.
    Migrator::new(pool.clone(), vec![Box::new(mig_one())])
        .migrate()
        .await
        .unwrap();

    // Status with [001_items (applied), 002_tags (pending)].
    let mid = Migrator::new(pool.clone(), vec![Box::new(mig_one()), Box::new(mig_two())]);
    assert_eq!(mid.plan_migrate().await.unwrap(), vec!["002_tags"]);
    let mid_status = mid.status_detailed().await.unwrap();
    assert_eq!(mid_status[0].state, MigrationState::Applied);
    assert!(mid_status[0].applied_at.is_some());
    assert!(mid_status[0].execution_ms.is_some());
    assert_eq!(mid_status[1].state, MigrationState::Pending);

    // Tampered 001_items SQL triggers ChecksumMismatch; missing 001_items triggers Missing.
    let tampered = Migrator::new(
        pool.clone(),
        vec![Box::new(SqlFileMigration::embedded(
            "001_items",
            "CREATE TABLE detailed_items (id INTEGER PRIMARY KEY, altered TEXT);",
            None,
        ))],
    );
    let tampered_status = tampered.status_detailed().await.unwrap();
    assert_eq!(tampered_status.len(), 1);
    assert_eq!(tampered_status[0].state, MigrationState::ChecksumMismatch);

    let missing = Migrator::new(pool, vec![Box::new(mig_two())]);
    let missing_status = missing.status_detailed().await.unwrap();
    assert_eq!(missing_status.len(), 2);
    assert_eq!(missing_status[0].id, "002_tags");
    assert_eq!(missing_status[0].state, MigrationState::Pending);
    assert_eq!(missing_status[1].id, "001_items");
    assert_eq!(missing_status[1].state, MigrationState::Missing);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_supports_non_transactional_migration_for_vacuum() {
    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(
        pool.clone(),
        vec![
            Box::new(CreateOrdersTable),
            Box::new(rustnx_data::SqlFileMigration::embedded(
                "20261207_002_vacuum",
                "-- rustnx:no-transaction\nVACUUM;",
                None,
            )),
        ],
    );
    let applied = migrator.migrate().await.unwrap();
    assert_eq!(
        applied,
        vec!["20261203_001_create_orders", "20261207_002_vacuum"]
    );
    assert_eq!(migrator.applied_migrations().await.unwrap(), applied);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_enforces_statement_timeout_and_rolls_back_atomically() {
    use std::time::Duration;

    struct SlowMigration;

    impl Migration for SlowMigration {
        fn id(&self) -> &str {
            "20261207_001_slow"
        }

        fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema
                    .execute("CREATE TABLE slow_items (id INTEGER PRIMARY KEY)")
                    .await?;
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(())
            })
        }

        fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
            Box::pin(async move {
                schema.execute("DROP TABLE IF EXISTS slow_items").await?;
                Ok(())
            })
        }
    }

    let pool = setup_sqlite_pool().await;
    let migrator = Migrator::new(pool.clone(), vec![Box::new(SlowMigration)])
        .with_statement_timeout(Duration::from_millis(50));

    match migrator.migrate().await {
        Err(DataError::Migration(msg)) => assert!(
            msg.contains("statement timeout"),
            "expected statement timeout error, got: {msg}"
        ),
        other => panic!("expected statement timeout Migration error, got: {other:?}"),
    }

    assert!(
        pool.execute_raw("SELECT COUNT(*) FROM slow_items")
            .await
            .is_err()
    );
    assert!(migrator.applied_migrations().await.unwrap().is_empty());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrator_defers_sqlite_foreign_keys_when_enabled() {
    let seed_sql = "CREATE TABLE parents (id INTEGER PRIMARY KEY);
         CREATE TABLE children (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL REFERENCES parents(id));
         INSERT INTO parents (id) VALUES (1);
         INSERT INTO children (id, parent_id) VALUES (10, 1);";
    let rebuild_parent_sql =
        "DELETE FROM parents WHERE id = 1; INSERT INTO parents (id) VALUES (1);";

    // Without defer_foreign_keys, deleting referenced parent immediately fails.
    let pool_strict = setup_sqlite_pool().await;
    pool_strict
        .execute_raw("PRAGMA foreign_keys = ON;")
        .await
        .unwrap();
    pool_strict.execute_raw(seed_sql).await.unwrap();
    let strict_mig = Migrator::new(
        pool_strict,
        vec![Box::new(rustnx_data::SqlFileMigration::embedded(
            "001_rebuild_parent",
            rebuild_parent_sql,
            None,
        ))],
    );
    assert!(strict_mig.migrate().await.is_err());

    // With `-- rustnx:defer-foreign-keys`, SQLite runs `PRAGMA defer_foreign_keys = ON` inside the step transaction.
    let pool_deferred = setup_sqlite_pool().await;
    pool_deferred
        .execute_raw("PRAGMA foreign_keys = ON;")
        .await
        .unwrap();
    pool_deferred.execute_raw(seed_sql).await.unwrap();
    let deferred_mig = Migrator::new(
        pool_deferred.clone(),
        vec![Box::new(rustnx_data::SqlFileMigration::embedded(
            "001_rebuild_parent",
            format!("-- rustnx:defer-foreign-keys\n{rebuild_parent_sql}"),
            None,
        ))],
    );
    assert_eq!(
        deferred_mig.migrate().await.unwrap(),
        vec!["001_rebuild_parent"]
    );
    assert!(
        pool_deferred
            .execute_raw("DELETE FROM parents WHERE id = 1")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn add_then_update_on_same_entity_preserves_insert_with_updated_values() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)])
            .migrate()
            .await
            .unwrap();

        let db = DbContext::new(pool.clone());
        db.set::<OrderItem>().add(&OrderItem {
            id: 1,
            customer: "Initial".to_string(),
            total_cents: 100,
        });
        db.set::<OrderItem>().update(&OrderItem {
            id: 1,
            customer: "UpdatedBeforeInsert".to_string(),
            total_cents: 250,
        });

        assert_eq!(db.state_of::<OrderItem>(&1), Some(EntityState::Added));
        let affected = db.save_changes().await.unwrap();
        assert_eq!(affected, 1);

        let verify = DbContext::new(pool);
        let stored = verify.set::<OrderItem>().find(1).await.unwrap().unwrap();
        assert_eq!(stored.customer, "UpdatedBeforeInsert");
        assert_eq!(stored.total_cents, 250);
    })
    .await;
}

#[tokio::test]
async fn save_changes_returns_concurrency_conflict_for_missing_update_or_delete_and_rolls_back() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)])
            .migrate()
            .await
            .unwrap();

        let db = DbContext::new(pool.clone());

        // 1. Update targeting non-existent row fails with ConcurrencyConflict.
        db.set::<OrderItem>().update(&OrderItem {
            id: 404,
            customer: "Ghost".to_string(),
            total_cents: 10,
        });
        assert!(matches!(
            db.save_changes().await,
            Err(DataError::ConcurrencyConflict(_))
        ));
        db.clear_tracker();

        // 2. Delete targeting non-existent row fails with ConcurrencyConflict.
        db.set::<OrderItem>().remove_by_key(&405);
        assert!(matches!(
            db.save_changes().await,
            Err(DataError::ConcurrencyConflict(_))
        ));
        db.clear_tracker();

        // 3. Combined valid insert + invalid update inside a transaction rolls back atomically via auto-savepoint.
        let tx = db.begin_transaction().await.unwrap();
        db.set::<OrderItem>().add(&OrderItem {
            id: 1,
            customer: "ShouldRollback".to_string(),
            total_cents: 500,
        });
        db.set::<OrderItem>().update(&OrderItem {
            id: 999,
            customer: "MissingTarget".to_string(),
            total_cents: 999,
        });
        assert!(matches!(
            db.save_changes().await,
            Err(DataError::ConcurrencyConflict(_))
        ));
        tx.commit().await.unwrap();

        let verify = DbContext::new(pool);
        assert_eq!(verify.set::<OrderItem>().count().await.unwrap(), 0);
    })
    .await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn default_sqlite_memory_pool_shares_single_database_even_when_max_connections_exceeds_one() {
    // Default options (`sqlite::memory:`) clamp to 1 connection.
    let pool_default = DbPool::connect(&DbContextOptions::default()).await.unwrap();
    Migrator::new(pool_default.clone(), vec![Box::new(CreateOrdersTable)])
        .migrate()
        .await
        .unwrap();

    let db_default = DbContext::new(pool_default.clone());
    db_default.set::<OrderItem>().add(&OrderItem {
        id: 1,
        customer: "DefaultPool".to_string(),
        total_cents: 100,
    });
    db_default.save_changes().await.unwrap();

    // Even when a caller explicitly sets max_connections: 10 / min_connections: 2 on unshared `sqlite::memory:`,
    // DbPool clamps to 1 persistent connection so concurrent queries see the same in-memory DB.
    let multi_opts = {
        let mut options = DbContextOptions::default();
        options.connection_string = "sqlite::memory:".to_string();
        options.max_connections = 10;
        options.min_connections = 2;
        options.acquire_timeout_secs = 5;
        options
    };
    let pool_clamped = DbPool::connect(&multi_opts).await.unwrap();
    Migrator::new(pool_clamped.clone(), vec![Box::new(CreateOrdersTable)])
        .migrate()
        .await
        .unwrap();

    let db_clamped = DbContext::new(pool_clamped.clone());
    db_clamped.set::<OrderItem>().add(&OrderItem {
        id: 2,
        customer: "ClampedPool".to_string(),
        total_cents: 200,
    });
    db_clamped.save_changes().await.unwrap();

    let ctx_a = DbContext::new(pool_default);
    let ctx_b = DbContext::new(pool_clamped);
    let set_a = ctx_a.set::<OrderItem>();
    let set_b = ctx_b.set::<OrderItem>();
    let (res_a, res_b) = tokio::join!(set_a.count(), set_b.count());
    assert_eq!(res_a.unwrap(), 1);
    assert_eq!(res_b.unwrap(), 1);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn database_health_check_hides_raw_error_by_default_and_allows_opt_in() {
    use rustnx_health_checks::{HealthCheck, HealthCheckContext, HealthStatus};
    use rustnx_hosting::CancellationToken;

    let pool = DbPool::connect_lazy(&DbContextOptions::new(
        "sqlite:///nonexistent_rustnx_health_dir/db.sqlite?mode=ro",
    ))
    .unwrap();
    let ctx = HealthCheckContext {
        cancellation_token: CancellationToken::new(),
    };

    let masked = DatabaseHealthCheck::new(pool.clone())
        .check(ctx.clone())
        .await;
    assert_eq!(masked.status, HealthStatus::Unhealthy);
    assert!(masked.error.is_none());

    let detailed = DatabaseHealthCheck::new(pool)
        .with_error_details(true)
        .check(ctx)
        .await;
    assert_eq!(detailed.status, HealthStatus::Unhealthy);
    assert!(detailed.error.is_some());
}

#[tokio::test]
async fn query_order_by_rejects_unmapped_columns() {
    common::for_each_backend(|test_db| async move {
        let pool = test_db.pool().await;
        Migrator::new(pool.clone(), vec![Box::new(CreateOrdersTable)])
            .migrate()
            .await
            .unwrap();

        let db = DbContext::new(pool);

        assert!(matches!(
            db.set::<OrderItem>()
                .query()
                .order_by(Column::<OrderItem, String>::new("password_hash"))
                .to_list()
                .await,
            Err(DataError::InvalidEntity(_))
        ));
        assert!(matches!(
            db.set::<OrderItem>()
                .query()
                .order_by(Column::<OrderItem, String>::new("password_hash"))
                .first_or_default()
                .await,
            Err(DataError::InvalidEntity(_))
        ));
        assert!(matches!(
            db.set::<OrderItem>()
                .query()
                .order_by(Column::<OrderItem, String>::new("password_hash"))
                .count()
                .await,
            Err(DataError::InvalidEntity(_))
        ));
        assert!(matches!(
            db.set::<OrderItem>()
                .query()
                .try_order_by("password_hash", Order::Asc),
            Err(DataError::InvalidEntity(_))
        ));
    })
    .await;
}

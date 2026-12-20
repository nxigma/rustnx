mod common;

use std::sync::Arc;

use common::TestDb;
use rustnx_data::{DataError, DbBackend, DbContext, Entity, EntityState, Row};

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "products")]
struct Product {
    #[key]
    id: i64,
    name: String,
    price: i64,
    note: Option<String>,
    #[concurrency_token]
    version: i64,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "tags")]
struct Tag {
    #[key]
    name: String,
}

fn product(id: i64, name: &str, price: i64) -> Product {
    Product {
        id,
        name: name.to_string(),
        price,
        note: None,
        version: 1,
    }
}

async fn context(test_db: Arc<TestDb>) -> DbContext {
    let db = test_db.context().await;
    for sql in [
        "CREATE TABLE products (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, price BIGINT NOT NULL, note VARCHAR(255), version BIGINT NOT NULL)",
        "CREATE TABLE tags (name VARCHAR(255) PRIMARY KEY)",
    ] {
        db.execute_raw(sql).await.unwrap();
    }
    if db.pool().backend() == DbBackend::Sqlite {
        for sql in [
            "CREATE TABLE assigned (col TEXT NOT NULL)",
            "CREATE TRIGGER assigned_name AFTER UPDATE OF name ON products BEGIN INSERT INTO assigned VALUES ('name'); END",
            "CREATE TRIGGER assigned_price AFTER UPDATE OF price ON products BEGIN INSERT INTO assigned VALUES ('price'); END",
            "CREATE TRIGGER assigned_note AFTER UPDATE OF note ON products BEGIN INSERT INTO assigned VALUES ('note'); END",
            "CREATE TRIGGER assigned_version AFTER UPDATE OF version ON products BEGIN INSERT INTO assigned VALUES ('version'); END",
        ] {
            db.execute_raw(sql).await.unwrap();
        }
    }
    db
}

async fn assigned_columns(db: &DbContext) -> Vec<String> {
    let rows = sqlx::query("SELECT col FROM assigned ORDER BY rowid")
        .fetch_all(db.pool().as_sqlite().expect("sqlite pool"))
        .await
        .unwrap();
    db.execute_raw("DELETE FROM assigned").await.unwrap();
    // Trigger firing order is not meaningful; compare sorted.
    let mut columns: Vec<String> = rows.iter().map(|row| row.get::<String, _>(0)).collect();
    columns.sort();
    columns
}

async fn load(db: &DbContext, id: i64) -> Product {
    db.set::<Product>()
        .find(id)
        .await
        .unwrap()
        .expect("product exists")
}

#[tokio::test]
async fn upsert_inserts_then_updates() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let products = db.set::<Product>();

        products.upsert(&product(1, "lamp", 100)).await.unwrap();
        products
            .upsert(&product(1, "desk lamp", 120))
            .await
            .unwrap();
        products
            .upsert_many(&[product(2, "chair", 300), product(1, "lamp", 90)])
            .await
            .unwrap();
        assert_eq!(products.upsert_many(&[]).await.unwrap(), 0);

        let rows = products
            .as_no_tracking()
            .order_by(Product::ID)
            .to_list()
            .await;
        assert_eq!(
            rows.unwrap(),
            [product(1, "lamp", 90), product(2, "chair", 300)]
        );
        // Upserts do not touch the change tracker.
        assert_eq!(db.tracked_count(), 0);

        // A key-only entity has nothing to update: an existing row is left alone.
        let tags = db.set::<Tag>();
        let tag = Tag {
            name: "new".to_string(),
        };
        tags.upsert(&tag).await.unwrap();
        tags.upsert(&tag).await.unwrap();
        assert_eq!(tags.count().await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn upsert_runs_inside_the_active_transaction() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let tx = db.begin_transaction().await.unwrap();
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(db.set::<Product>().count().await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn set_based_update_and_delete_affect_matching_rows_only() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        db.set::<Product>()
            .upsert_many(&[
                product(1, "lamp", 100),
                product(2, "chair", 300),
                product(3, "desk", 500),
            ])
            .await
            .unwrap();

        let updated = db
            .set::<Product>()
            .query()
            .filter(Product::PRICE.ge(300))
            .execute_update(|s| {
                s.set(Product::NOTE, "premium").set(Product::PRICE, 250);
            })
            .await
            .unwrap();
        assert_eq!(updated, 2);
        assert_eq!(db.tracked_count(), 0, "nothing was loaded");

        let deleted = db
            .set::<Product>()
            .query()
            .filter(Product::NOTE.is_null())
            .execute_delete()
            .await
            .unwrap();
        assert_eq!(deleted, 1);

        let rows = db
            .set::<Product>()
            .as_no_tracking()
            .order_by(Product::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|p| (p.id, p.price, p.note.as_deref()))
                .collect::<Vec<_>>(),
            [(2, 250, Some("premium")), (3, 250, Some("premium"))]
        );

        // With no filter every row is affected, like EF Core.
        let cleared = db.set::<Product>().query().execute_delete().await.unwrap();
        assert_eq!(cleared, 2);
    })
    .await;
}

#[tokio::test]
async fn set_based_operations_reject_unsupported_clauses() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;

        let paged = db.set::<Product>().query().take(1).execute_delete().await;
        assert!(matches!(paged, Err(DataError::InvalidEntity(m)) if m.contains("take")));

        let empty = db.set::<Product>().query().execute_update(|_| {}).await;
        assert!(matches!(empty, Err(DataError::InvalidEntity(_))));
    })
    .await;
}

#[tokio::test]
async fn tracked_updates_write_only_changed_columns() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let is_sqlite = db.pool().backend() == DbBackend::Sqlite;
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();

        let mut lamp = load(&db, 1).await;
        lamp.price = 110;
        db.set::<Product>().update(&lamp);
        assert_eq!(db.save_changes().await.unwrap(), 1);
        if is_sqlite {
            assert_eq!(assigned_columns(&db).await, ["price"]);
        }

        // Saved values become the new originals: the next change is diffed against them.
        lamp.note = Some("on sale".to_string());
        db.set::<Product>().update(&lamp);
        db.save_changes().await.unwrap();
        if is_sqlite {
            assert_eq!(assigned_columns(&db).await, ["note"]);
        }

        // Marked modified without changes: no statement.
        db.set::<Product>().update(&lamp);
        assert_eq!(db.state_of::<Product>(&1), Some(EntityState::Modified));
        assert_eq!(db.save_changes().await.unwrap(), 0);
        if is_sqlite {
            assert!(assigned_columns(&db).await.is_empty());
        }
        assert_eq!(db.state_of::<Product>(&1), Some(EntityState::Unchanged));

        assert_eq!(
            db.set::<Product>().find_no_tracking(1).await.unwrap(),
            Some(lamp)
        );
    })
    .await;
}

#[tokio::test]
async fn null_transitions_are_detected() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let is_sqlite = db.pool().backend() == DbBackend::Sqlite;
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();
        let mut lamp = load(&db, 1).await;

        lamp.note = Some(String::new());
        db.set::<Product>().update(&lamp);
        db.save_changes().await.unwrap();
        if is_sqlite {
            assert_eq!(
                assigned_columns(&db).await,
                ["note"],
                "NULL -> empty string"
            );
        }

        lamp.note = None;
        db.set::<Product>().update(&lamp);
        db.save_changes().await.unwrap();
        if is_sqlite {
            assert_eq!(
                assigned_columns(&db).await,
                ["note"],
                "empty string -> NULL"
            );
        }

        db.set::<Product>().update(&lamp);
        db.save_changes().await.unwrap();
        if is_sqlite {
            assert!(assigned_columns(&db).await.is_empty(), "NULL -> NULL");
        }
    })
    .await;
}

#[tokio::test]
async fn untracked_updates_write_every_column() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let is_sqlite = db.pool().backend() == DbBackend::Sqlite;
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();

        let mut detached = product(1, "lamp", 100);
        detached.price = 150;
        db.set::<Product>().update(&detached);
        db.save_changes().await.unwrap();
        if is_sqlite {
            assert_eq!(
                assigned_columns(&db).await,
                ["name", "note", "price", "version"]
            );
        }
    })
    .await;
}

#[tokio::test]
async fn stale_concurrency_token_conflicts_and_rolls_back() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();
        let mut lamp = load(&db, 1).await;

        // Another writer bumps the token after we loaded the row.
        db.execute_raw("UPDATE products SET price = 999, version = 2 WHERE id = 1")
            .await
            .unwrap();

        lamp.price = 110;
        lamp.version += 1; // user-managed token
        db.set::<Product>().update(&lamp);
        db.set::<Product>().add(&product(2, "chair", 300));
        let result = db.save_changes().await;
        assert!(matches!(result, Err(DataError::ConcurrencyConflict(_))));

        // The whole save rolled back: the added row was not kept either.
        assert_eq!(db.set::<Product>().count().await.unwrap(), 1);
        let stored = db
            .set::<Product>()
            .find_no_tracking(1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((stored.price, stored.version), (999, 2));
    })
    .await;
}

#[tokio::test]
async fn current_token_saves_and_checks_the_original_value() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();
        let mut lamp = load(&db, 1).await;

        lamp.price = 110;
        lamp.version += 1;
        db.set::<Product>().update(&lamp);
        db.save_changes().await.unwrap();

        // The saved token (2) is now the original; a second change still matches.
        lamp.price = 120;
        lamp.version += 1;
        db.set::<Product>().update(&lamp);
        db.save_changes().await.unwrap();
        let stored = db
            .set::<Product>()
            .find_no_tracking(1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((stored.price, stored.version), (120, 3));
    })
    .await;
}

#[tokio::test]
async fn detached_entities_check_the_token_they_carry() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        db.set::<Product>()
            .upsert(&product(1, "lamp", 100))
            .await
            .unwrap();
        db.execute_raw("UPDATE products SET version = 5 WHERE id = 1")
            .await
            .unwrap();

        let stale = product(1, "lamp", 200); // version 1
        db.set::<Product>().update(&stale);
        assert!(matches!(
            db.save_changes().await,
            Err(DataError::ConcurrencyConflict(_))
        ));
        db.clear_tracker();

        db.set::<Product>().remove(&stale);
        assert!(matches!(
            db.save_changes().await,
            Err(DataError::ConcurrencyConflict(_))
        ));
        db.clear_tracker();

        let current = Product {
            version: 5,
            ..stale.clone()
        };
        db.set::<Product>().remove(&current);
        db.save_changes().await.unwrap();
        assert_eq!(db.set::<Product>().count().await.unwrap(), 0);
    })
    .await;
}

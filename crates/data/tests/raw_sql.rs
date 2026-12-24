mod common;

use std::sync::Arc;

use common::TestDb;
use rustnx_data::{DataError, DbBackend, DbContext, Entity, FromRow};

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "prices")]
struct Price {
    #[key]
    id: i64,
    instrument: String,
    day: i64,
    close: i64,
    note: Option<String>,
}

#[derive(Debug, PartialEq, FromRow)]
struct Latest {
    instrument: String,
    close: i64,
}

fn price(id: i64, instrument: &str, day: i64, close: i64) -> Price {
    Price {
        id,
        instrument: instrument.to_string(),
        day,
        close,
        note: None,
    }
}

async fn context(test_db: Arc<TestDb>) -> DbContext {
    let db = test_db.context().await;
    db.execute_raw("CREATE TABLE prices (id BIGINT PRIMARY KEY, instrument VARCHAR(16) NOT NULL, day BIGINT NOT NULL, close BIGINT NOT NULL, note VARCHAR(64))")
        .await
        .unwrap();
    db.set::<Price>()
        .upsert_many(&[
            price(1, "BTC", 1, 100),
            price(2, "BTC", 2, 110),
            price(3, "ETH", 1, 10),
            price(4, "ETH", 2, 12),
            price(5, "SOL", 2, 3),
        ])
        .await
        .unwrap();
    db
}

/// The `n`-th placeholder in the backend's syntax.
fn p(db: &DbContext, n: usize) -> String {
    match db.pool().backend() {
        DbBackend::Postgres => format!("${n}"),
        _ => "?".to_string(),
    }
}

#[tokio::test]
async fn sql_query_maps_rows_to_entities_and_projections() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let sql = format!(
            "SELECT id, instrument, day, close, note, 1 AS extra FROM prices WHERE day >= {} ORDER BY id",
            p(&db, 1)
        );
        let rows = db.sql_query::<Price>(sql).bind(2i64).to_list().await.unwrap();
        let fluent = db
            .set::<Price>()
            .query()
            .as_no_tracking()
            .filter(Price::DAY.ge(2))
            .order_by(Price::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(rows, fluent);
        assert_eq!(db.tracked_count(), 0, "raw queries are not tracked");

        // A missing mapped column names the column.
        let missing = db
            .sql_query::<Price>("SELECT id, instrument FROM prices")
            .to_list()
            .await;
        assert!(
            matches!(&missing, Err(DataError::Database(err)) if err.to_string().contains("day")),
            "{missing:?}"
        );

        let first = db
            .sql_query::<Price>(format!("SELECT * FROM prices WHERE id = {}", p(&db, 1)))
            .bind(3i64)
            .first_or_default()
            .await
            .unwrap();
        assert_eq!(first, Some(price(3, "ETH", 1, 10)));

        let latest: Vec<Latest> = db
            .sql_query_as::<Latest>(
                "SELECT instrument, close FROM prices WHERE day = 2 ORDER BY instrument",
            )
            .to_list()
            .await
            .unwrap();
        assert_eq!(
            latest[0],
            Latest {
                instrument: "BTC".into(),
                close: 110
            }
        );
        let total: Option<(i64,)> = db
            .sql_query_as::<(i64,)>("SELECT COUNT(*) FROM prices")
            .first_or_default()
            .await
            .unwrap();
        assert_eq!(total, Some((5,)));
    })
    .await;
}

#[tokio::test]
async fn sql_execute_and_queries_join_the_active_transaction() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let tx = db.begin_transaction().await.unwrap();
        let updated = db
            .sql_execute(format!(
                "UPDATE prices SET note = {} WHERE instrument = {}",
                p(&db, 1),
                p(&db, 2)
            ))
            .bind("halved")
            .bind("BTC")
            .execute()
            .await
            .unwrap();
        assert_eq!(updated, 2);
        let inside = db
            .sql_query::<Price>("SELECT * FROM prices WHERE note IS NOT NULL")
            .to_list()
            .await
            .unwrap();
        assert_eq!(inside.len(), 2, "the query sees the transaction's writes");
        tx.rollback().await.unwrap();
        let after = db
            .sql_query::<Price>("SELECT * FROM prices WHERE note IS NOT NULL")
            .to_list()
            .await
            .unwrap();
        assert!(after.is_empty());
    })
    .await;
}

#[tokio::test]
async fn one_filter_serves_the_fluent_api_and_raw_sql() {
    common::for_each_backend(|test_db| async move {
        let db = context(test_db).await;
        let filter = || {
            Price::DAY
                .ge(2)
                .and(Price::INSTRUMENT.is_in(["BTC", "SOL"]))
                .or(Price::INSTRUMENT.like("ET%").and(Price::CLOSE.lt(11)))
        };
        let fluent = db
            .set::<Price>()
            .query()
            .as_no_tracking()
            .filter(filter())
            .order_by(Price::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(fluent.iter().map(|p| p.id).collect::<Vec<_>>(), [2, 3, 5]);

        // The fragment's placeholders start after the query's own first parameter.
        let fragment = db.set::<Price>().filter_sql(filter(), 2).unwrap();
        if db.pool().backend() == DbBackend::Postgres {
            assert!(fragment.sql.contains("$2"), "{}", fragment.sql);
            assert!(!fragment.sql.contains("$1"), "{}", fragment.sql);
        }
        let sql = format!(
            "SELECT p.* FROM prices p WHERE p.close > {} AND ({}) ORDER BY p.id",
            p(&db, 1),
            fragment.sql
        );
        let raw = db
            .sql_query::<Price>(sql)
            .bind(0i64)
            .bind_all(fragment.params)
            .to_list()
            .await
            .unwrap();
        assert_eq!(raw, fluent);
    })
    .await;
}

#[cfg(all(feature = "sqlite", feature = "postgres", feature = "mysql"))]
#[tokio::test]
async fn typed_pool_access_reports_the_backend() {
    common::for_each_backend(|test_db| async move {
        let db = test_db.context().await;
        match db.pool().backend() {
            DbBackend::Postgres => {
                assert!(db.postgres().is_ok());
                assert!(matches!(
                    db.sqlite(),
                    Err(DataError::UnsupportedBackend {
                        backend: DbBackend::Postgres,
                        feature: "sqlite()"
                    })
                ));
            }
            DbBackend::Sqlite => {
                assert!(db.sqlite().is_ok());
                assert!(matches!(
                    db.mysql(),
                    Err(DataError::UnsupportedBackend {
                        feature: "mysql()",
                        ..
                    })
                ));
            }
            DbBackend::Mysql => {
                assert!(db.mysql().is_ok());
                assert!(matches!(
                    db.postgres(),
                    Err(DataError::UnsupportedBackend {
                        feature: "postgres()",
                        ..
                    })
                ));
            }
            _ => {}
        }
    })
    .await;
}

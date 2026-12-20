//! `DbContextOptions::sqlite` pragmas are applied to every pool connection.
#![cfg(feature = "sqlite")]

use rustnx_data::{DbContextOptions, DbPool, SqliteJournalMode, SqliteSynchronous};
use rustnx_hosting::{Configuration, MemoryConfigurationProvider};
use serde_json::json;
use sqlx::Row;

fn file_db(dir: &tempfile::TempDir) -> String {
    format!("sqlite://{}?mode=rwc", dir.path().join("app.db").display())
}

async fn pragma(conn: &mut sqlx::SqliteConnection, name: &str) -> String {
    let row = sqlx::query(&format!("PRAGMA {name}"))
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    match row.try_get::<String, _>(0) {
        Ok(text) => text,
        Err(_) => row.try_get::<i64, _>(0).unwrap().to_string(),
    }
}

#[tokio::test]
async fn applies_pragmas_to_every_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = DbContextOptions::new(file_db(&dir));
    options.max_connections = 2;
    options.min_connections = 0;
    options.sqlite.journal_mode = Some(SqliteJournalMode::Wal);
    options.sqlite.synchronous = Some(SqliteSynchronous::Normal);
    options.sqlite.busy_timeout_ms = Some(1234);
    let pool = DbPool::connect(&options).await.unwrap();

    // Hold two connections at once so both are fresh pool connections.
    let mut first = pool.as_sqlite().unwrap().acquire().await.unwrap();
    let mut second = pool.as_sqlite().unwrap().acquire().await.unwrap();
    for conn in [&mut *first, &mut *second] {
        assert_eq!(pragma(conn, "journal_mode").await, "wal");
        assert_eq!(pragma(conn, "synchronous").await, "1"); // NORMAL
        assert_eq!(pragma(conn, "busy_timeout").await, "1234");
    }
}

#[tokio::test]
async fn leaves_sqlite_defaults_when_unset() {
    let dir = tempfile::tempdir().unwrap();
    let pool = DbPool::connect(&DbContextOptions::new(file_db(&dir)))
        .await
        .unwrap();
    let mut conn = pool.as_sqlite().unwrap().acquire().await.unwrap();
    assert_eq!(pragma(&mut conn, "journal_mode").await, "delete");
    assert_eq!(pragma(&mut conn, "synchronous").await, "2"); // FULL
    assert_eq!(pragma(&mut conn, "busy_timeout").await, "5000"); // sqlx default
}

#[test]
fn binds_sqlite_options_from_configuration() {
    let config = Configuration::new();
    config
        .add_provider(MemoryConfigurationProvider::new(json!({
            "Database": {
                "connection_string": "sqlite://app.db",
                "sqlite": {
                    "journal_mode": "wal",
                    "synchronous": "normal",
                    "busy_timeout_ms": 2500
                }
            }
        })))
        .unwrap();
    let options: DbContextOptions = config.bind("Database").unwrap();
    assert_eq!(options.sqlite.journal_mode, Some(SqliteJournalMode::Wal));
    assert_eq!(options.sqlite.synchronous, Some(SqliteSynchronous::Normal));
    assert_eq!(options.sqlite.busy_timeout_ms, Some(2500));
}

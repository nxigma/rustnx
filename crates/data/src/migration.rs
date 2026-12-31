use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sea_query::{
    ColumnDef, Expr, Order, Query, Table, TableCreateStatement, TableDropStatement,
    Values as SeaValues,
};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;

use crate::backend::{DbBackend, DbPool, DbRow, DriverConnection};
use crate::entity::col;
use crate::error::{DataError, Result};

pub type MigrationFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

const MIGRATIONS_TABLE: &str = "__rustnx_migrations";
const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);
const PG_MIGRATION_LOCK_KEY: i64 = 0x5255_5354_4E58_4D49_u64 as i64;
const AUDIT_COLUMNS: [(&str, &str); 3] = [
    ("checksum", "VARCHAR(64) NOT NULL DEFAULT ''"),
    ("applied_at", "BIGINT NOT NULL DEFAULT 0"),
    ("execution_ms", "BIGINT NOT NULL DEFAULT 0"),
];

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn pg_lock_key(lock_key: Option<&str>) -> i64 {
    match lock_key {
        None => PG_MIGRATION_LOCK_KEY,
        Some(custom) => {
            let digest = Sha256::digest(custom.as_bytes());
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&digest[..8]);
            i64::from_be_bytes(bytes)
        }
    }
}

fn pg_try_lock_sql(lock_key: Option<&str>) -> String {
    let key = pg_lock_key(lock_key);
    format!("SELECT CAST(CASE WHEN pg_try_advisory_lock({key}) THEN 1 ELSE 0 END AS BIGINT)")
}

fn pg_unlock_sql(lock_key: Option<&str>) -> String {
    let key = pg_lock_key(lock_key);
    format!("SELECT CAST(CASE WHEN pg_advisory_unlock({key}) THEN 1 ELSE 0 END AS BIGINT)")
}

fn mysql_lock_expr(lock_key: Option<&str>) -> String {
    match lock_key {
        None => "CONCAT('rustnx_mig_', LEFT(SHA2(COALESCE(DATABASE(), 'default'), 256), 32))"
            .to_string(),
        Some(custom) => {
            let key_hash = &sha256_hex(custom.as_bytes())[..32];
            format!(
                "CONCAT('rustnx_mig_', LEFT(SHA2(CONCAT(COALESCE(DATABASE(), 'default'), ':', '{key_hash}'), 256), 32))"
            )
        }
    }
}

fn mysql_get_lock_sql(lock_key: Option<&str>, timeout_secs: u64) -> String {
    let expr = mysql_lock_expr(lock_key);
    format!(
        "SELECT COALESCE(CAST(GET_LOCK({expr}, {}) AS SIGNED), -1)",
        timeout_secs.min(i32::MAX as u64)
    )
}

fn mysql_release_lock_sql(lock_key: Option<&str>) -> String {
    let expr = mysql_lock_expr(lock_key);
    format!("SELECT COALESCE(CAST(RELEASE_LOCK({expr}) AS SIGNED), -1)")
}

fn is_sqlite_busy_error(err: &sqlx::Error) -> bool {
    if let Some(db_err) = err.as_database_error()
        && let Some(code) = db_err.code()
        && matches!(code.as_ref(), "5" | "6" | "261" | "517" | "773")
    {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("database is locked") || msg.contains("database table is locked")
}

fn sql_has_directive(sql: &str, directive: &str) -> bool {
    for line in sql.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(comment) = trimmed.strip_prefix("--") else {
            break;
        };
        if comment.trim().eq_ignore_ascii_case(directive) {
            return true;
        }
    }
    false
}

fn pg_set_timeout_sql(setting: &str, timeout: Duration, local: bool) -> String {
    let ms = if timeout.is_zero() {
        0
    } else {
        timeout.as_millis().max(1).min(i32::MAX as u128)
    };
    let scope = if local { "LOCAL" } else { "SESSION" };
    format!("SET {scope} {setting} = '{ms}ms'")
}

fn pg_reset_timeout_sql(setting: &str) -> String {
    format!("RESET {setting}")
}

fn mysql_set_lock_wait_timeout_sql(timeout: Duration) -> String {
    let secs = if timeout.is_zero() {
        1
    } else {
        timeout.as_secs().clamp(1, 31_536_000)
    };
    format!("SET SESSION lock_wait_timeout = {secs}")
}

fn mysql_set_max_execution_time_sql(timeout: Duration) -> String {
    let ms = if timeout.is_zero() {
        0
    } else {
        timeout.as_millis().max(1).min(u32::MAX as u128)
    };
    format!("SET SESSION max_execution_time = {ms}")
}

async fn sqlite_begin_immediate(conn: &mut DriverConnection, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match conn.execute_raw("BEGIN IMMEDIATE").await {
            Ok(_) => return Ok(()),
            Err(DataError::Database(err)) if is_sqlite_busy_error(&err) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(DataError::Migration(format!(
                        "timed out after {}ms acquiring sqlite migration lock: {err}",
                        timeout.as_millis()
                    )));
                }
                tokio::time::sleep(LOCK_POLL_INTERVAL).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn write_new_file(path: &Path, contents: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                DataError::Migration(format!("migration file already exists: {}", path.display()))
            } else {
                DataError::Migration(format!("failed to create {}: {err}", path.display()))
            }
        })?;
    file.write_all(contents.as_bytes()).map_err(|err| {
        DataError::Migration(format!("failed to write {}: {err}", path.display()))
    })?;
    Ok(())
}

fn history_table_create_stmt() -> TableCreateStatement {
    Table::create()
        .table(col(MIGRATIONS_TABLE))
        .if_not_exists()
        .col(
            ColumnDef::new(col("id"))
                .string_len(255)
                .not_null()
                .primary_key(),
        )
        .col(
            ColumnDef::new(col("checksum"))
                .string_len(64)
                .not_null()
                .default(""),
        )
        .col(
            ColumnDef::new(col("applied_at"))
                .big_integer()
                .not_null()
                .default(0_i64),
        )
        .col(
            ColumnDef::new(col("execution_ms"))
                .big_integer()
                .not_null()
                .default(0_i64),
        )
        .take()
}

async fn ensure_history_columns(backend: DbBackend, conn: &mut DriverConnection) -> Result<()> {
    match backend {
        DbBackend::Sqlite => {
            let rows = conn
                .fetch_all_bound(
                    &format!("PRAGMA table_info('{MIGRATIONS_TABLE}')"),
                    SeaValues(Vec::new()),
                )
                .await?;
            let mut existing = HashSet::with_capacity(rows.len());
            for row in rows {
                existing.insert(row.try_get::<String, _>(1)?);
            }
            for (name, def) in AUDIT_COLUMNS {
                if !existing.contains(name) {
                    conn.execute_raw(&format!(
                        "ALTER TABLE {MIGRATIONS_TABLE} ADD COLUMN {name} {def}"
                    ))
                    .await?;
                }
            }
        }
        DbBackend::Postgres => {
            for (name, def) in AUDIT_COLUMNS {
                conn.execute_raw(&format!(
                    "ALTER TABLE {MIGRATIONS_TABLE} ADD COLUMN IF NOT EXISTS {name} {def}"
                ))
                .await?;
            }
        }
        DbBackend::Mysql => {
            let rows = conn
                .fetch_all_bound(
                    "SELECT column_name FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = ?",
                    SeaValues(vec![MIGRATIONS_TABLE.into()]),
                )
                .await?;
            let mut existing = HashSet::with_capacity(rows.len());
            for row in rows {
                existing.insert(row.try_get::<String, _>(0)?.to_ascii_lowercase());
            }
            for (name, def) in AUDIT_COLUMNS {
                if !existing.contains(name) {
                    conn.execute_raw(&format!(
                        "ALTER TABLE {MIGRATIONS_TABLE} ADD COLUMN {name} {def}"
                    ))
                    .await?;
                }
            }
        }
    }
    Ok(())
}

fn applied_records_query(backend: DbBackend) -> (String, SeaValues) {
    let mut select = Query::select();
    select
        .columns([
            col("id"),
            col("checksum"),
            col("applied_at"),
            col("execution_ms"),
        ])
        .from(col(MIGRATIONS_TABLE))
        .order_by(col("id"), Order::Asc);
    backend.build_select(&select)
}

fn decode_applied_records(rows: Vec<DbRow>) -> Result<Vec<AppliedMigration>> {
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        records.push(AppliedMigration {
            id: row.try_get::<String, _>(0)?,
            checksum: row.try_get::<String, _>(1)?,
            applied_at: row.try_get::<i64, _>(2)?,
            execution_ms: row.try_get::<i64, _>(3)?,
        });
    }
    Ok(records)
}

/// Helper passed to [`Migration::up`] and [`Migration::down`] for DDL execution.
pub struct SchemaManager<'a> {
    pool: &'a DbPool,
    conn: &'a AsyncMutex<Option<DriverConnection>>,
}

impl<'a> SchemaManager<'a> {
    /// Returns the underlying [`DbPool`].
    ///
    /// Note: issuing queries directly through this pool inside [`Migration::up`] or
    /// [`Migration::down`] bypasses the migration transaction and may deadlock if the pool
    /// has `max_connections == 1`. Prefer [`SchemaManager::execute`], [`SchemaManager::create_table`],
    /// and [`SchemaManager::drop_table`].
    pub fn pool(&self) -> &DbPool {
        self.pool
    }

    async fn execute_sql(&self, sql: &str) -> Result<u64> {
        let mut guard = self.conn.lock().await;
        let connection = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        connection.execute_raw(sql).await
    }

    pub async fn create_table(&self, stmt: &TableCreateStatement) -> Result<()> {
        let sql = self.pool().backend().build_table_create(stmt);
        self.execute_sql(&sql).await?;
        Ok(())
    }

    pub async fn drop_table(&self, stmt: &TableDropStatement) -> Result<()> {
        let sql = self.pool().backend().build_table_drop(stmt);
        self.execute_sql(&sql).await?;
        Ok(())
    }

    pub async fn execute(&self, sql: &str) -> Result<u64> {
        self.execute_sql(sql).await
    }

    /// Defers foreign key constraint checks until commit within the active migration transaction.
    ///
    /// On SQLite, toggling `PRAGMA foreign_keys` inside a transaction has no effect; use
    /// `PRAGMA defer_foreign_keys = ON` (invoked by this method) instead.
    pub async fn defer_foreign_keys(&self) -> Result<()> {
        match self.pool().backend() {
            DbBackend::Sqlite => {
                self.execute_sql("PRAGMA defer_foreign_keys = ON").await?;
            }
            DbBackend::Postgres => {
                self.execute_sql("SET CONSTRAINTS ALL DEFERRED").await?;
            }
            DbBackend::Mysql => {}
        }
        Ok(())
    }
}

struct MigrationLock {
    backend: DbBackend,
    lock_key: Option<String>,
    sqlite_in_tx: AtomicBool,
    force_close_on_release: AtomicBool,
    conn: Arc<AsyncMutex<Option<DriverConnection>>>,
}

impl MigrationLock {
    async fn acquire(pool: &DbPool, timeout: Duration, lock_key: Option<&str>) -> Result<Self> {
        let mut conn = pool.acquire_connection().await?;
        let backend = pool.backend();
        let deadline = tokio::time::Instant::now() + timeout;

        match backend {
            DbBackend::Sqlite => {
                if let Err(err) = sqlite_begin_immediate(&mut conn, timeout).await {
                    let _ = conn.close().await;
                    return Err(err);
                }
            }
            DbBackend::Postgres => {
                let try_sql = pg_try_lock_sql(lock_key);
                loop {
                    let row = match conn.fetch_optional_raw(&try_sql).await {
                        Ok(Some(row)) => row,
                        Ok(None) => {
                            let _ = conn.close().await;
                            return Err(DataError::Database(sqlx::Error::RowNotFound));
                        }
                        Err(err) => {
                            let _ = conn.close().await;
                            return Err(err);
                        }
                    };
                    let acquired = match row.try_get::<i64, _>(0) {
                        Ok(v) => v == 1,
                        Err(err) => {
                            let _ = conn.close().await;
                            return Err(DataError::Database(err));
                        }
                    };
                    if acquired {
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        let _ = conn.close().await;
                        return Err(DataError::Migration(format!(
                            "timed out after {}ms acquiring postgres advisory migration lock",
                            timeout.as_millis()
                        )));
                    }
                    tokio::time::sleep(LOCK_POLL_INTERVAL).await;
                }
            }
            DbBackend::Mysql => {
                let get_sql = mysql_get_lock_sql(lock_key, timeout.as_secs());
                let row = match conn.fetch_optional_raw(&get_sql).await {
                    Ok(Some(row)) => row,
                    Ok(None) => {
                        let _ = conn.close().await;
                        return Err(DataError::Database(sqlx::Error::RowNotFound));
                    }
                    Err(err) => {
                        let _ = conn.close().await;
                        return Err(err);
                    }
                };
                let status = match row.try_get::<i64, _>(0) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = conn.close().await;
                        return Err(DataError::Database(err));
                    }
                };
                match status {
                    1 => {}
                    0 => {
                        let _ = conn.close().await;
                        return Err(DataError::Migration(format!(
                            "timed out after {}s acquiring mysql advisory migration lock",
                            timeout.as_secs()
                        )));
                    }
                    other => {
                        let _ = conn.close().await;
                        return Err(DataError::Migration(format!(
                            "failed to acquire mysql advisory migration lock (GET_LOCK returned {other})"
                        )));
                    }
                }
            }
        }

        Ok(Self {
            backend,
            lock_key: lock_key.map(ToOwned::to_owned),
            sqlite_in_tx: AtomicBool::new(backend == DbBackend::Sqlite),
            force_close_on_release: AtomicBool::new(false),
            conn: Arc::new(AsyncMutex::new(Some(conn))),
        })
    }

    async fn pause_sqlite_tx_for_non_transactional(&self) -> Result<()> {
        if self.backend != DbBackend::Sqlite || !self.sqlite_in_tx.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut guard = self.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        conn.execute_raw("COMMIT").await?;
        self.sqlite_in_tx.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn resume_sqlite_tx(&self, timeout: Duration) -> Result<()> {
        if self.backend != DbBackend::Sqlite || self.sqlite_in_tx.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut guard = self.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        sqlite_begin_immediate(conn, timeout).await?;
        self.sqlite_in_tx.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn apply_step_timeouts(
        &self,
        transactional: bool,
        ddl_lock_timeout: Option<Duration>,
        statement_timeout: Option<Duration>,
    ) -> Result<()> {
        match self.backend {
            DbBackend::Sqlite => Ok(()),
            DbBackend::Postgres => {
                let local = transactional;
                if let Some(t) = ddl_lock_timeout {
                    self.execute_raw(&pg_set_timeout_sql("lock_timeout", t, local))
                        .await?;
                }
                if let Some(t) = statement_timeout {
                    self.execute_raw(&pg_set_timeout_sql("statement_timeout", t, local))
                        .await?;
                }
                Ok(())
            }
            DbBackend::Mysql => {
                if let Some(t) = ddl_lock_timeout {
                    self.execute_raw(&mysql_set_lock_wait_timeout_sql(t))
                        .await?;
                }
                if let Some(t) = statement_timeout {
                    self.execute_raw(&mysql_set_max_execution_time_sql(t))
                        .await?;
                }
                Ok(())
            }
        }
    }

    async fn reset_session_timeouts(
        &self,
        transactional: bool,
        ddl_lock_timeout: Option<Duration>,
        statement_timeout: Option<Duration>,
    ) {
        match self.backend {
            DbBackend::Sqlite => {}
            DbBackend::Postgres => {
                if !transactional {
                    if ddl_lock_timeout.is_some()
                        && let Err(err) = self
                            .execute_raw(&pg_reset_timeout_sql("lock_timeout"))
                            .await
                    {
                        tracing::warn!(error = %err, "failed to reset postgres lock_timeout; will close connection");
                        self.force_close_on_release.store(true, Ordering::SeqCst);
                    }
                    if statement_timeout.is_some()
                        && let Err(err) = self
                            .execute_raw(&pg_reset_timeout_sql("statement_timeout"))
                            .await
                    {
                        tracing::warn!(error = %err, "failed to reset postgres statement_timeout; will close connection");
                        self.force_close_on_release.store(true, Ordering::SeqCst);
                    }
                }
            }
            DbBackend::Mysql => {
                if ddl_lock_timeout.is_some()
                    && let Err(err) = self
                        .execute_raw("SET SESSION lock_wait_timeout = DEFAULT")
                        .await
                {
                    tracing::warn!(error = %err, "failed to reset mysql lock_wait_timeout; will close connection");
                    self.force_close_on_release.store(true, Ordering::SeqCst);
                }
                if statement_timeout.is_some()
                    && let Err(err) = self
                        .execute_raw("SET SESSION max_execution_time = DEFAULT")
                        .await
                {
                    tracing::warn!(error = %err, "failed to reset mysql max_execution_time; will close connection");
                    self.force_close_on_release.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    fn schema_manager<'a>(&'a self, pool: &'a DbPool) -> SchemaManager<'a> {
        SchemaManager {
            pool,
            conn: &self.conn,
        }
    }

    async fn execute_raw(&self, sql: &str) -> Result<u64> {
        let mut guard = self.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        conn.execute_raw(sql).await
    }

    async fn execute_bound(&self, sql: &str, values: SeaValues) -> Result<u64> {
        let mut guard = self.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        conn.execute_bound(sql, values).await
    }

    async fn fetch_all_bound(&self, sql: &str, values: SeaValues) -> Result<Vec<DbRow>> {
        let mut guard = self.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        conn.fetch_all_bound(sql, values).await
    }

    async fn begin_step(&self, step_name: &str) -> Result<()> {
        match self.backend {
            DbBackend::Sqlite => {
                self.execute_raw(&format!("SAVEPOINT {step_name}")).await?;
            }
            DbBackend::Postgres | DbBackend::Mysql => {
                self.execute_raw("BEGIN").await?;
            }
        }
        Ok(())
    }

    async fn commit_step(&self, step_name: &str) -> Result<()> {
        match self.backend {
            DbBackend::Sqlite => {
                self.execute_raw(&format!("RELEASE SAVEPOINT {step_name}"))
                    .await?;
            }
            DbBackend::Postgres | DbBackend::Mysql => {
                self.execute_raw("COMMIT").await?;
            }
        }
        Ok(())
    }

    async fn rollback_step(&self, step_name: &str) -> Result<()> {
        match self.backend {
            DbBackend::Sqlite => {
                self.execute_raw(&format!("ROLLBACK TO SAVEPOINT {step_name}"))
                    .await?;
                self.execute_raw(&format!("RELEASE SAVEPOINT {step_name}"))
                    .await?;
            }
            DbBackend::Postgres | DbBackend::Mysql => {
                self.execute_raw("ROLLBACK").await?;
            }
        }
        Ok(())
    }

    async fn release(self, commit_sqlite: bool) -> Result<()> {
        let mut guard = self.conn.lock().await;
        let Some(conn) = guard.as_mut() else {
            return Ok(());
        };

        let release_res: Result<()> = match self.backend {
            DbBackend::Sqlite => {
                if !self.sqlite_in_tx.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    let sql = if commit_sqlite { "COMMIT" } else { "ROLLBACK" };
                    if let Err(err) = conn.execute_raw(sql).await {
                        if commit_sqlite {
                            let _ = conn.execute_raw("ROLLBACK").await;
                        }
                        Err(err)
                    } else {
                        self.sqlite_in_tx.store(false, Ordering::SeqCst);
                        Ok(())
                    }
                }
            }
            DbBackend::Postgres => {
                let unlock_sql = pg_unlock_sql(self.lock_key.as_deref());
                match conn.fetch_optional_raw(&unlock_sql).await {
                    Ok(Some(row)) => match row.try_get::<i64, _>(0) {
                        Ok(1) => Ok(()),
                        Ok(other) => {
                            tracing::warn!(
                                unlocked = other,
                                "postgres pg_advisory_unlock returned unexpected value"
                            );
                            Err(DataError::Migration(format!(
                                "failed to release postgres advisory migration lock (returned {other})"
                            )))
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "failed to decode pg_advisory_unlock result"
                            );
                            Err(DataError::Database(err))
                        }
                    },
                    Ok(None) => Err(DataError::Database(sqlx::Error::RowNotFound)),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to execute pg_advisory_unlock");
                        Err(err)
                    }
                }
            }
            DbBackend::Mysql => {
                let unlock_sql = mysql_release_lock_sql(self.lock_key.as_deref());
                match conn.fetch_optional_raw(&unlock_sql).await {
                    Ok(Some(row)) => match row.try_get::<i64, _>(0) {
                        Ok(1) => Ok(()),
                        Ok(other) => {
                            tracing::warn!(
                                released = other,
                                "mysql RELEASE_LOCK returned unexpected value"
                            );
                            Err(DataError::Migration(format!(
                                "failed to release mysql advisory migration lock (returned {other})"
                            )))
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "failed to decode mysql RELEASE_LOCK result"
                            );
                            Err(DataError::Database(err))
                        }
                    },
                    Ok(None) => Err(DataError::Database(sqlx::Error::RowNotFound)),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to execute mysql RELEASE_LOCK");
                        Err(err)
                    }
                }
            }
        };

        let conn = guard.take();
        drop(guard);
        if (release_res.is_err() || self.force_close_on_release.load(Ordering::SeqCst))
            && let Some(conn) = conn
        {
            let _ = conn.close().await;
        }
        release_res
    }
}

impl Drop for MigrationLock {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.conn.try_lock() {
            if let Some(conn) = guard.take()
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                handle.spawn(async move {
                    let _ = conn.close().await;
                });
            }
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let conn = Arc::clone(&self.conn);
            handle.spawn(async move {
                let taken = conn.lock().await.take();
                if let Some(conn) = taken {
                    let _ = conn.close().await;
                }
            });
        }
    }
}

/// Code-first schema migration.
pub trait Migration: Send + Sync {
    /// Unique ordered identifier (e.g. `"20261203_001_create_orders"`).
    fn id(&self) -> &str;

    /// Optional deterministic checksum used to verify applied migrations were not modified.
    fn checksum(&self) -> Option<String> {
        None
    }

    /// Whether [`Migrator`] wraps this migration inside a transaction (`true` by default).
    ///
    /// Return `false` for operations disallowed inside transactions (such as PostgreSQL
    /// `CREATE INDEX CONCURRENTLY` or `VACUUM`).
    fn transactional(&self) -> bool {
        true
    }

    /// Whether [`Migrator`] enables deferred foreign keys (`PRAGMA defer_foreign_keys = ON` on
    /// SQLite, `SET CONSTRAINTS ALL DEFERRED` on PostgreSQL) inside a transactional migration.
    fn defer_foreign_keys(&self) -> bool {
        false
    }

    /// Applies the migration.
    fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a>;

    /// Reverts the migration.
    fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a>;
}

/// Applies and rolls back [`Migration`]s while tracking history in `__rustnx_migrations`.
pub struct Migrator {
    pool: DbPool,
    migrations: Vec<Box<dyn Migration>>,
    lock_timeout: Duration,
    statement_timeout: Option<Duration>,
    ddl_lock_timeout: Option<Duration>,
    lock_key: Option<String>,
    verify_checksums: bool,
    allow_out_of_order: bool,
    allow_missing_applied: bool,
}

impl Migrator {
    pub fn new(pool: DbPool, migrations: Vec<Box<dyn Migration>>) -> Self {
        Self {
            pool,
            migrations,
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            statement_timeout: None,
            ddl_lock_timeout: None,
            lock_key: None,
            verify_checksums: true,
            allow_out_of_order: false,
            allow_missing_applied: false,
        }
    }

    /// Configures how long [`Migrator::migrate`] and [`Migrator::rollback_last`] wait to acquire
    /// the database migration lock.
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// Returns the configured database migration lock acquisition timeout.
    pub fn lock_timeout(&self) -> Duration {
        self.lock_timeout
    }

    /// Configures a per-migration execution timeout (`tokio::time::timeout` plus PostgreSQL
    /// `statement_timeout` / MySQL `max_execution_time`).
    pub fn with_statement_timeout(mut self, timeout: Duration) -> Self {
        self.statement_timeout = Some(timeout);
        self
    }

    /// Returns the configured migration statement timeout, if any.
    pub fn statement_timeout(&self) -> Option<Duration> {
        self.statement_timeout
    }

    /// Configures how long DDL statements wait for table locks (PostgreSQL `lock_timeout` /
    /// MySQL `lock_wait_timeout`) so migrations fail fast instead of queueing production traffic.
    pub fn with_ddl_lock_timeout(mut self, timeout: Duration) -> Self {
        self.ddl_lock_timeout = Some(timeout);
        self
    }

    /// Returns the configured DDL table lock timeout, if any.
    pub fn ddl_lock_timeout(&self) -> Option<Duration> {
        self.ddl_lock_timeout
    }

    /// Configures an optional custom lock key namespace for PostgreSQL/MySQL advisory locks.
    pub fn with_lock_key(mut self, key: impl Into<String>) -> Self {
        self.lock_key = Some(key.into());
        self
    }

    /// Returns the configured custom lock key namespace, if any.
    pub fn lock_key(&self) -> Option<&str> {
        self.lock_key.as_deref()
    }

    /// Enables or disables checksum verification against applied migrations in `__rustnx_migrations`.
    pub fn with_verify_checksums(mut self, verify: bool) -> Self {
        self.verify_checksums = verify;
        self
    }

    /// Enables or disables allowing pending migrations that sort before already-applied migrations.
    pub fn with_allow_out_of_order(mut self, allow: bool) -> Self {
        self.allow_out_of_order = allow;
        self
    }

    /// Enables or disables tolerating applied database migrations absent from the local migrator list.
    ///
    /// Lets several modules share one history table, each with a migrator that registers only
    /// its own migrations. [`Migrator::rollback_last`] then skips the records of the others.
    pub fn with_allow_missing_applied(mut self, allow: bool) -> Self {
        self.allow_missing_applied = allow;
        self
    }

    fn validate_registered_migrations(&self) -> Result<()> {
        let mut seen = HashSet::with_capacity(self.migrations.len());
        for migration in &self.migrations {
            let id = migration.id();
            if id.is_empty() || id.trim() != id || id.len() > 255 {
                return Err(DataError::Migration(format!(
                    "invalid migration id {id:?}: must be 1..=255 characters without leading/trailing whitespace"
                )));
            }
            if !seen.insert(id) {
                return Err(DataError::Migration(format!(
                    "duplicate migration id '{id}'"
                )));
            }
        }
        Ok(())
    }

    /// Ensures the migration history table exists with all audit columns.
    pub async fn ensure_history_table(&self) -> Result<()> {
        let mut conn = self.pool.acquire_connection().await?;
        let create_sql = self
            .pool
            .backend()
            .build_table_create(&history_table_create_stmt());
        conn.execute_raw(create_sql.as_str()).await?;
        ensure_history_columns(self.pool.backend(), &mut conn).await
    }

    async fn ensure_history_table_locked(&self, lock: &MigrationLock) -> Result<()> {
        let create_sql = self
            .pool
            .backend()
            .build_table_create(&history_table_create_stmt());
        let mut guard = lock.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or_else(|| DataError::Migration("migration connection closed".to_string()))?;
        conn.execute_raw(create_sql.as_str()).await?;
        ensure_history_columns(self.pool.backend(), conn).await
    }

    /// Returns detailed audit records for already-applied migrations in ascending ID order.
    pub async fn applied_migration_records(&self) -> Result<Vec<AppliedMigration>> {
        self.ensure_history_table().await?;
        let (sql, values) = applied_records_query(self.pool.backend());
        let rows = self.pool.fetch_all_bound(&sql, values).await?;
        decode_applied_records(rows)
    }

    /// Returns the list of already-applied migration IDs in ascending order.
    pub async fn applied_migrations(&self) -> Result<Vec<String>> {
        Ok(self
            .applied_migration_records()
            .await?
            .into_iter()
            .map(|r| r.id)
            .collect())
    }

    async fn applied_migration_records_locked(
        &self,
        lock: &MigrationLock,
    ) -> Result<Vec<AppliedMigration>> {
        self.ensure_history_table_locked(lock).await?;
        let (sql, values) = applied_records_query(self.pool.backend());
        let rows = lock.fetch_all_bound(&sql, values).await?;
        decode_applied_records(rows)
    }

    fn validate_against_applied(
        &self,
        applied_records: &[AppliedMigration],
    ) -> Result<Vec<String>> {
        let registered_by_id: HashMap<&str, (usize, &dyn Migration)> = self
            .migrations
            .iter()
            .enumerate()
            .map(|(idx, m)| (m.id(), (idx, m.as_ref())))
            .collect();
        let applied_by_id: HashMap<&str, &AppliedMigration> =
            applied_records.iter().map(|r| (r.id.as_str(), r)).collect();

        if !self.allow_missing_applied {
            for record in applied_records {
                if !registered_by_id.contains_key(record.id.as_str()) {
                    return Err(DataError::Migration(format!(
                        "applied migration '{}' in database is missing from migrator; enable with_allow_missing_applied(true) to override",
                        record.id
                    )));
                }
            }
        }

        if self.verify_checksums {
            for record in applied_records {
                if let Some(&(_, migration)) = registered_by_id.get(record.id.as_str())
                    && !record.checksum.is_empty()
                    && let Some(local_checksum) = migration.checksum()
                    && record.checksum != local_checksum
                {
                    return Err(DataError::Migration(format!(
                        "checksum mismatch for applied migration '{}': database has '{}', local migration has '{}'",
                        record.id, record.checksum, local_checksum
                    )));
                }
            }
        }

        let max_applied_idx = self
            .migrations
            .iter()
            .enumerate()
            .filter(|(_, m)| applied_by_id.contains_key(m.id()))
            .map(|(idx, _)| idx)
            .max();

        if !self.allow_out_of_order
            && let Some(last_applied_idx) = max_applied_idx
        {
            let last_applied_id = self.migrations[last_applied_idx].id();
            for (idx, migration) in self.migrations.iter().enumerate() {
                if idx < last_applied_idx && !applied_by_id.contains_key(migration.id()) {
                    return Err(DataError::Migration(format!(
                        "out-of-order pending migration '{}' precedes already-applied migration '{}'; enable with_allow_out_of_order(true) to override",
                        migration.id(),
                        last_applied_id
                    )));
                }
            }
        }

        Ok(self
            .migrations
            .iter()
            .filter(|m| !applied_by_id.contains_key(m.id()))
            .map(|m| m.id().to_string())
            .collect())
    }

    /// Validates migration integrity and returns the ordered pending migration IDs without applying DDL (`--dry-run`).
    pub async fn plan_migrate(&self) -> Result<Vec<String>> {
        self.validate_registered_migrations()?;
        let applied_records = self.applied_migration_records().await?;
        self.validate_against_applied(&applied_records)
    }

    /// Applies all pending migrations atomically (DDL + history insert in one transaction per migration)
    /// while holding a database-level migration lock, and returns the newly applied migration IDs.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        self.validate_registered_migrations()?;
        let lock =
            MigrationLock::acquire(&self.pool, self.lock_timeout, self.lock_key.as_deref()).await?;
        let mut newly_applied = Vec::new();
        let mut sqlite_commit_on_release = true;

        let result: Result<()> = async {
            let applied_records = self.applied_migration_records_locked(&lock).await?;
            let pending_ids: HashSet<String> = self
                .validate_against_applied(&applied_records)?
                .into_iter()
                .collect();

            let schema = lock.schema_manager(&self.pool);

            for (idx, migration) in self.migrations.iter().enumerate() {
                let id = migration.id().to_string();
                if !pending_ids.contains(&id) {
                    continue;
                }

                let transactional = migration.transactional();
                let defer_fks = migration.defer_foreign_keys();
                let step_name = format!("rustnx_mig_{idx}");
                let checksum = migration.checksum().unwrap_or_default();

                if transactional {
                    lock.begin_step(&step_name).await?;
                } else {
                    lock.pause_sqlite_tx_for_non_transactional().await?;
                }

                tracing::info!(migration = %id, transactional, "applying migration");

                let step_res: Result<i64> = async {
                    lock.apply_step_timeouts(
                        transactional,
                        self.ddl_lock_timeout,
                        self.statement_timeout,
                    )
                    .await?;
                    if transactional && defer_fks {
                        schema.defer_foreign_keys().await?;
                    }

                    let started = tokio::time::Instant::now();
                    if let Some(stmt_timeout) = self.statement_timeout {
                        tokio::time::timeout(stmt_timeout, migration.up(&schema))
                            .await
                            .map_err(|_| {
                                DataError::Migration(format!(
                                    "migration '{id}' exceeded statement timeout of {}ms",
                                    stmt_timeout.as_millis()
                                ))
                            })??;
                    } else {
                        migration.up(&schema).await?;
                    }
                    let execution_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;

                    if !transactional {
                        lock.reset_session_timeouts(
                            false,
                            self.ddl_lock_timeout,
                            self.statement_timeout,
                        )
                        .await;
                        lock.resume_sqlite_tx(self.lock_timeout).await?;
                    }

                    let applied_at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;

                    let mut insert = Query::insert();
                    insert
                        .into_table(col(MIGRATIONS_TABLE))
                        .columns([
                            col("id"),
                            col("checksum"),
                            col("applied_at"),
                            col("execution_ms"),
                        ])
                        .values_panic([
                            id.clone().into(),
                            checksum.into(),
                            applied_at.into(),
                            execution_ms.into(),
                        ]);
                    let (sql, values) = self.pool.backend().build_insert(&insert);
                    lock.execute_bound(&sql, values).await?;
                    Ok(execution_ms)
                }
                .await;

                match step_res {
                    Ok(execution_ms) => {
                        if transactional {
                            if let Err(err) = lock.commit_step(&step_name).await {
                                if let Err(rb_err) = lock.rollback_step(&step_name).await {
                                    tracing::warn!(
                                        step = %step_name,
                                        error = %rb_err,
                                        "failed to roll back migration step after commit failure"
                                    );
                                    sqlite_commit_on_release = false;
                                }
                                lock.reset_session_timeouts(
                                    true,
                                    self.ddl_lock_timeout,
                                    self.statement_timeout,
                                )
                                .await;
                                return Err(err);
                            }
                            lock.reset_session_timeouts(
                                true,
                                self.ddl_lock_timeout,
                                self.statement_timeout,
                            )
                            .await;
                        }
                        tracing::info!(migration = %id, execution_ms, "applied migration");
                        newly_applied.push(id);
                    }
                    Err(err) => {
                        tracing::warn!(
                            migration = %id,
                            error = %err,
                            transactional,
                            "migration failed"
                        );
                        if transactional {
                            if let Err(rb_err) = lock.rollback_step(&step_name).await {
                                tracing::warn!(
                                    step = %step_name,
                                    error = %rb_err,
                                    "failed to roll back migration step"
                                );
                                sqlite_commit_on_release = false;
                            }
                        } else {
                            lock.reset_session_timeouts(
                                false,
                                self.ddl_lock_timeout,
                                self.statement_timeout,
                            )
                            .await;
                        }
                        return Err(err);
                    }
                }
            }

            Ok(())
        }
        .await;

        let commit_sqlite =
            sqlite_commit_on_release && (result.is_ok() || !newly_applied.is_empty());
        let release_res = lock.release(commit_sqlite).await;
        result?;
        release_res?;

        Ok(newly_applied)
    }

    /// Atomically rolls back the most recently applied migration while holding the database-level
    /// migration lock, returning its ID if one was rolled back.
    ///
    /// "Most recent" is the highest migration ID, not the latest `applied_at`. An applied
    /// migration that is not registered on this migrator is an error, unless
    /// [`Migrator::with_allow_missing_applied`] is enabled: then the most recent *registered*
    /// migration is rolled back, other records stay untouched, and the result is `None` when
    /// no registered migration is applied.
    pub async fn rollback_last(&self) -> Result<Option<String>> {
        self.validate_registered_migrations()?;
        let lock =
            MigrationLock::acquire(&self.pool, self.lock_timeout, self.lock_key.as_deref()).await?;
        let mut sqlite_commit_on_release = true;

        let result: Result<Option<String>> = async {
            let applied = self.applied_migration_records_locked(&lock).await?;
            let mut target = None;
            for record in applied.iter().rev() {
                if let Some(migration) = self.migrations.iter().find(|m| m.id() == record.id) {
                    target = Some((record.id.clone(), migration));
                    break;
                }
                if !self.allow_missing_applied {
                    return Err(DataError::Migration(format!(
                        "applied migration '{}' not found in migrator; enable with_allow_missing_applied(true) to roll back the latest registered migration instead",
                        record.id
                    )));
                }
            }
            let Some((last_id, migration)) = target else {
                return Ok(None);
            };

            let transactional = migration.transactional();
            let defer_fks = migration.defer_foreign_keys();
            let step_name = "rustnx_mig_rollback";
            if transactional {
                lock.begin_step(step_name).await?;
            } else {
                lock.pause_sqlite_tx_for_non_transactional().await?;
            }
            tracing::info!(migration = %last_id, transactional, "rolling back migration");

            let schema = lock.schema_manager(&self.pool);
            let mut delete = Query::delete();
            delete
                .from_table(col(MIGRATIONS_TABLE))
                .and_where(Expr::col(col("id")).eq(last_id.clone()));
            let (sql, values) = self.pool.backend().build_delete(&delete);

            let step_res: Result<i64> = async {
                lock.apply_step_timeouts(
                    transactional,
                    self.ddl_lock_timeout,
                    self.statement_timeout,
                )
                .await?;
                if transactional && defer_fks {
                    schema.defer_foreign_keys().await?;
                }

                let started = tokio::time::Instant::now();
                if let Some(stmt_timeout) = self.statement_timeout {
                    tokio::time::timeout(stmt_timeout, migration.down(&schema))
                        .await
                        .map_err(|_| {
                            DataError::Migration(format!(
                                "migration '{last_id}' rollback exceeded statement timeout of {}ms",
                                stmt_timeout.as_millis()
                            ))
                        })??;
                } else {
                    migration.down(&schema).await?;
                }
                let execution_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;

                if !transactional {
                    lock.reset_session_timeouts(
                        false,
                        self.ddl_lock_timeout,
                        self.statement_timeout,
                    )
                    .await;
                    lock.resume_sqlite_tx(self.lock_timeout).await?;
                }

                lock.execute_bound(&sql, values).await?;
                Ok(execution_ms)
            }
            .await;

            match step_res {
                Ok(execution_ms) => {
                    if transactional {
                        if let Err(err) = lock.commit_step(step_name).await {
                            if let Err(rb_err) = lock.rollback_step(step_name).await {
                                tracing::warn!(
                                    step = %step_name,
                                    error = %rb_err,
                                    "failed to roll back migration step after commit failure"
                                );
                                sqlite_commit_on_release = false;
                            }
                            lock.reset_session_timeouts(
                                true,
                                self.ddl_lock_timeout,
                                self.statement_timeout,
                            )
                            .await;
                            return Err(err);
                        }
                        lock.reset_session_timeouts(
                            true,
                            self.ddl_lock_timeout,
                            self.statement_timeout,
                        )
                        .await;
                    }
                    tracing::info!(migration = %last_id, execution_ms, "rolled back migration");
                    Ok(Some(last_id))
                }
                Err(err) => {
                    tracing::warn!(
                        migration = %last_id,
                        error = %err,
                        transactional,
                        "migration rollback failed"
                    );
                    if transactional {
                        if let Err(rb_err) = lock.rollback_step(step_name).await {
                            tracing::warn!(
                                step = %step_name,
                                error = %rb_err,
                                "failed to roll back migration step"
                            );
                            sqlite_commit_on_release = false;
                        }
                    } else {
                        lock.reset_session_timeouts(
                            false,
                            self.ddl_lock_timeout,
                            self.statement_timeout,
                        )
                        .await;
                    }
                    Err(err)
                }
            }
        }
        .await;

        let commit_sqlite = sqlite_commit_on_release && result.is_ok();
        let release_res = lock.release(commit_sqlite).await;
        let rolled_back = result?;
        release_res?;

        Ok(rolled_back)
    }

    /// Loads `<id>.up.sql` (and optional `<id>.down.sql`) migrations from `dir`.
    pub fn from_dir(pool: DbPool, dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        if !dir.exists() {
            return Ok(Self::new(pool, Vec::new()));
        }

        let entries = fs::read_dir(dir).map_err(|err| {
            DataError::Migration(format!(
                "failed to read migrations directory {}: {err}",
                dir.display()
            ))
        })?;

        let mut pairs: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|err| DataError::Migration(err.to_string()))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(id) = file_name.strip_suffix(".up.sql") {
                let id = id.to_string();
                pairs.entry(id).or_default().0 = Some(path);
            } else if let Some(id) = file_name.strip_suffix(".down.sql") {
                let id = id.to_string();
                pairs.entry(id).or_default().1 = Some(path);
            }
        }

        let mut migrations: Vec<Box<dyn Migration>> = Vec::new();
        for (id, (up_path, down_path)) in pairs {
            let Some(up_path) = up_path else {
                if let Some(down_path) = down_path {
                    return Err(DataError::Migration(format!(
                        "orphaned down migration without matching .up.sql: '{}'",
                        down_path.display()
                    )));
                }
                continue;
            };
            let up_sql = fs::read_to_string(&up_path).map_err(|err| {
                DataError::Migration(format!("failed to read {}: {err}", up_path.display()))
            })?;
            let down_sql = match down_path {
                Some(path) => Some(fs::read_to_string(&path).map_err(|err| {
                    DataError::Migration(format!("failed to read {}: {err}", path.display()))
                })?),
                None => None,
            };
            migrations.push(Box::new(SqlFileMigration {
                id,
                up_sql,
                down_sql,
            }));
        }

        Ok(Self::new(pool, migrations))
    }

    /// Returns the status (`applied: true/false`) of every migration known to this migrator.
    pub async fn status(&self) -> Result<Vec<MigrationStatus>> {
        let applied = self.applied_migrations().await?;
        Ok(self
            .migrations
            .iter()
            .map(|m| {
                let id = m.id().to_string();
                let is_applied = applied.iter().any(|a| a == &id);
                MigrationStatus {
                    id,
                    applied: is_applied,
                }
            })
            .collect())
    }

    /// Returns detailed status diagnostics (including checksum mismatches and missing applied
    /// database records) for CLI reporting and operational checks.
    pub async fn status_detailed(&self) -> Result<Vec<MigrationStatusEntry>> {
        self.validate_registered_migrations()?;
        let applied_records = self.applied_migration_records().await?;
        let applied_by_id: HashMap<&str, &AppliedMigration> =
            applied_records.iter().map(|r| (r.id.as_str(), r)).collect();
        let registered_ids: HashSet<&str> = self.migrations.iter().map(|m| m.id()).collect();

        let mut entries = Vec::with_capacity(self.migrations.len() + applied_records.len());
        for migration in &self.migrations {
            let id = migration.id().to_string();
            if let Some(record) = applied_by_id.get(id.as_str()) {
                let mismatch = !record.checksum.is_empty()
                    && migration
                        .checksum()
                        .is_some_and(|local| local != record.checksum);
                entries.push(MigrationStatusEntry {
                    id,
                    state: if mismatch {
                        MigrationState::ChecksumMismatch
                    } else {
                        MigrationState::Applied
                    },
                    applied_at: Some(record.applied_at),
                    execution_ms: Some(record.execution_ms),
                });
            } else {
                entries.push(MigrationStatusEntry {
                    id,
                    state: MigrationState::Pending,
                    applied_at: None,
                    execution_ms: None,
                });
            }
        }

        for record in &applied_records {
            if !registered_ids.contains(record.id.as_str()) {
                entries.push(MigrationStatusEntry {
                    id: record.id.clone(),
                    state: MigrationState::Missing,
                    applied_at: Some(record.applied_at),
                    execution_ms: Some(record.execution_ms),
                });
            }
        }

        Ok(entries)
    }
}

/// Audit record for an applied migration stored in `__rustnx_migrations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub id: String,
    pub checksum: String,
    pub applied_at: i64,
    pub execution_ms: i64,
}

/// Lifecycle state of a migration reported by [`Migrator::status_detailed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationState {
    Applied,
    Pending,
    ChecksumMismatch,
    Missing,
}

/// Detailed diagnostic entry returned by [`Migrator::status_detailed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatusEntry {
    pub id: String,
    pub state: MigrationState,
    pub applied_at: Option<i64>,
    pub execution_ms: Option<i64>,
}

/// Static metadata generated at compile time by `rustnx-data-build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationMeta {
    pub id: &'static str,
    pub version: &'static str,
    pub name: &'static str,
    pub checksum: &'static str,
}

/// Status of a migration in [`Migrator::status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatus {
    pub id: String,
    pub applied: bool,
}

/// A SQL-file-backed [`Migration`] (`<id>.up.sql` / `<id>.down.sql`).
pub struct SqlFileMigration {
    id: String,
    up_sql: String,
    down_sql: Option<String>,
}

impl SqlFileMigration {
    /// Creates an embedded SQL migration from static/owned SQL strings.
    pub fn embedded(
        id: impl Into<String>,
        up_sql: impl Into<String>,
        down_sql: Option<&str>,
    ) -> Self {
        Self {
            id: id.into(),
            up_sql: up_sql.into(),
            down_sql: down_sql.map(ToOwned::to_owned),
        }
    }
}

impl Migration for SqlFileMigration {
    fn id(&self) -> &str {
        &self.id
    }

    fn checksum(&self) -> Option<String> {
        Some(sha256_hex(self.up_sql.as_bytes()))
    }

    fn transactional(&self) -> bool {
        !sql_has_directive(&self.up_sql, "rustnx:no-transaction")
            && !self
                .down_sql
                .as_deref()
                .is_some_and(|d| sql_has_directive(d, "rustnx:no-transaction"))
    }

    fn defer_foreign_keys(&self) -> bool {
        sql_has_directive(&self.up_sql, "rustnx:defer-foreign-keys")
            || self
                .down_sql
                .as_deref()
                .is_some_and(|d| sql_has_directive(d, "rustnx:defer-foreign-keys"))
    }

    fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            if !self.up_sql.trim().is_empty() {
                schema.execute(&self.up_sql).await?;
            }
            Ok(())
        })
    }

    fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            let Some(down_sql) = &self.down_sql else {
                return Err(DataError::Migration(format!(
                    "migration '{}' has no .down.sql file",
                    self.id
                )));
            };
            if !down_sql.trim().is_empty() {
                schema.execute(down_sql).await?;
            }
            Ok(())
        })
    }
}

/// Scaffolds a timestamped `<id>.up.sql` and `<id>.down.sql` pair in `dir`.
pub fn scaffold_sql_migration(dir: impl AsRef<Path>, name: &str) -> Result<(PathBuf, PathBuf)> {
    let dir = dir.as_ref();
    fs::create_dir_all(dir).map_err(|err| {
        DataError::Migration(format!(
            "failed to create migrations directory {}: {err}",
            dir.display()
        ))
    })?;

    let sanitized: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('_');
    if sanitized.is_empty() {
        return Err(DataError::Migration(
            "migration name must contain alphanumeric characters".to_string(),
        ));
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let id = format!("{ts}_{sanitized}");
    let up_path = dir.join(format!("{id}.up.sql"));
    let down_path = dir.join(format!("{id}.down.sql"));

    write_new_file(&up_path, &format!("-- Migration {id} (up)\n"))?;
    if let Err(err) = write_new_file(&down_path, &format!("-- Migration {id} (down)\n")) {
        let _ = fs::remove_file(&up_path);
        return Err(err);
    }

    Ok((up_path, down_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_is_deterministic_64_char_lowercase() {
        let hash = sha256_hex(b"CREATE TABLE items (id INT);");
        assert_eq!(hash.len(), 64);
        assert!(
            hash.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(hash, sha256_hex(b"CREATE TABLE items (id INT);"));
        assert_ne!(hash, sha256_hex(b"CREATE TABLE items (id BIGINT);"));
    }

    #[test]
    fn advisory_lock_sql_generators_produce_expected_queries() {
        assert_eq!(
            pg_try_lock_sql(None),
            "SELECT CAST(CASE WHEN pg_try_advisory_lock(5932739705687264585) THEN 1 ELSE 0 END AS BIGINT)"
        );
        assert_eq!(
            pg_unlock_sql(None),
            "SELECT CAST(CASE WHEN pg_advisory_unlock(5932739705687264585) THEN 1 ELSE 0 END AS BIGINT)"
        );
        assert_ne!(pg_try_lock_sql(Some("tenant_a")), pg_try_lock_sql(None));
        assert_eq!(
            pg_try_lock_sql(Some("tenant_a")),
            pg_try_lock_sql(Some("tenant_a"))
        );

        assert_eq!(
            mysql_get_lock_sql(None, 30),
            "SELECT COALESCE(CAST(GET_LOCK(CONCAT('rustnx_mig_', LEFT(SHA2(COALESCE(DATABASE(), 'default'), 256), 32)), 30) AS SIGNED), -1)"
        );
        assert_eq!(
            mysql_release_lock_sql(None),
            "SELECT COALESCE(CAST(RELEASE_LOCK(CONCAT('rustnx_mig_', LEFT(SHA2(COALESCE(DATABASE(), 'default'), 256), 32))) AS SIGNED), -1)"
        );

        let custom_mysql = mysql_get_lock_sql(Some("evil'); DROP TABLE orders;--"), 15);
        assert!(custom_mysql.contains("COALESCE(DATABASE(), 'default')"));
        assert!(!custom_mysql.contains("DROP TABLE"));
    }

    #[test]
    fn sql_directive_parsing_detects_leading_directives_only() {
        assert!(sql_has_directive(
            "\n-- comment\n-- rustnx:no-transaction\nCREATE INDEX CONCURRENTLY idx ON t(a);",
            "rustnx:no-transaction"
        ));
        assert!(sql_has_directive(
            "-- RUSTNX:DEFER-FOREIGN-KEYS\nDELETE FROM parents;",
            "rustnx:defer-foreign-keys"
        ));
        assert!(!sql_has_directive(
            "CREATE TABLE t (id INT);\n-- rustnx:no-transaction",
            "rustnx:no-transaction"
        ));
    }

    #[test]
    fn session_timeout_sql_generators_produce_expected_queries() {
        assert_eq!(
            pg_set_timeout_sql("lock_timeout", Duration::from_millis(500), true),
            "SET LOCAL lock_timeout = '500ms'"
        );
        assert_eq!(
            pg_set_timeout_sql("statement_timeout", Duration::from_secs(5), false),
            "SET SESSION statement_timeout = '5000ms'"
        );
        assert_eq!(pg_reset_timeout_sql("lock_timeout"), "RESET lock_timeout");
        assert_eq!(
            mysql_set_lock_wait_timeout_sql(Duration::from_secs(3)),
            "SET SESSION lock_wait_timeout = 3"
        );
        assert_eq!(
            mysql_set_max_execution_time_sql(Duration::from_millis(2500)),
            "SET SESSION max_execution_time = 2500"
        );
    }

    #[test]
    fn write_new_file_refuses_to_overwrite_existing_file() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("rustnx_mig_create_new_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("001_test.up.sql");

        write_new_file(&path, "first").unwrap();
        match write_new_file(&path, "second") {
            Err(DataError::Migration(msg)) => assert!(msg.contains("already exists")),
            other => panic!("expected AlreadyExists migration error, got: {other:?}"),
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");

        let _ = fs::remove_dir_all(&dir);
    }
}

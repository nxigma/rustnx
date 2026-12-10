use std::sync::Once;
use std::time::Duration;

use sea_query::{
    DeleteStatement, InsertStatement, MysqlQueryBuilder, PostgresQueryBuilder, QueryBuilder,
    SelectStatement, SqliteQueryBuilder, UpdateStatement, Value as SeaValue, Values as SeaValues,
};
use serde::Deserialize;
use sqlx::any::{AnyArguments, AnyConnectOptions, AnyPoolOptions, AnyRow};
use sqlx::query::Query as SqlxQuery;
use sqlx::{Any, AnyPool, Executor};

use crate::error::{DataError, Result};
use crate::tracker::QueryTrackingBehavior;

static DRIVERS_INIT: Once = Once::new();

fn ensure_drivers() {
    DRIVERS_INIT.call_once(|| {
        sqlx::any::install_default_drivers();
    });
}

/// Supported SQL database dialects for query generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbBackend {
    Sqlite,
    Postgres,
    Mysql,
}

impl DbBackend {
    /// Infers the backend dialect from a connection URL.
    pub fn from_connection_string(url: &str) -> Self {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
            Self::Postgres
        } else if lower.starts_with("mysql://") || lower.starts_with("mariadb://") {
            Self::Mysql
        } else {
            Self::Sqlite
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
        }
    }

    pub(crate) fn build_select(self, stmt: &SelectStatement) -> (String, SeaValues) {
        match self {
            Self::Sqlite => stmt.build(SqliteQueryBuilder),
            Self::Postgres => stmt.build(PostgresQueryBuilder),
            Self::Mysql => stmt.build(MysqlQueryBuilder),
        }
    }

    pub(crate) fn build_insert(self, stmt: &InsertStatement) -> (String, SeaValues) {
        match self {
            Self::Sqlite => stmt.build(SqliteQueryBuilder),
            Self::Postgres => stmt.build(PostgresQueryBuilder),
            Self::Mysql => stmt.build(MysqlQueryBuilder),
        }
    }

    pub(crate) fn build_update(self, stmt: &UpdateStatement) -> (String, SeaValues) {
        match self {
            Self::Sqlite => stmt.build(SqliteQueryBuilder),
            Self::Postgres => stmt.build(PostgresQueryBuilder),
            Self::Mysql => stmt.build(MysqlQueryBuilder),
        }
    }

    pub(crate) fn build_delete(self, stmt: &DeleteStatement) -> (String, SeaValues) {
        match self {
            Self::Sqlite => stmt.build(SqliteQueryBuilder),
            Self::Postgres => stmt.build(PostgresQueryBuilder),
            Self::Mysql => stmt.build(MysqlQueryBuilder),
        }
    }

    pub(crate) fn build_table_create(self, stmt: &sea_query::TableCreateStatement) -> String {
        match self {
            Self::Sqlite => stmt.to_string(SqliteQueryBuilder),
            Self::Postgres => stmt.to_string(PostgresQueryBuilder),
            Self::Mysql => stmt.to_string(MysqlQueryBuilder),
        }
    }

    pub(crate) fn build_table_drop(self, stmt: &sea_query::TableDropStatement) -> String {
        match self {
            Self::Sqlite => stmt.to_string(SqliteQueryBuilder),
            Self::Postgres => stmt.to_string(PostgresQueryBuilder),
            Self::Mysql => stmt.to_string(MysqlQueryBuilder),
        }
    }
}

/// Configuration options for [`DbPool`] and `DbContext`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct DbContextOptions {
    pub connection_string: String,
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout_secs: u64,
    pub query_tracking_behavior: QueryTrackingBehavior,
}

fn is_unshared_sqlite_memory(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let (base, query) = lower.split_once('?').unwrap_or((&lower, ""));
    let has_shared_cache = query.split('&').any(|part| part == "cache=shared");
    if has_shared_cache {
        return false;
    }
    let is_memory_uri = matches!(base, ":memory:" | "sqlite::memory:" | "sqlite://:memory:");
    let is_memory_mode =
        lower.starts_with("sqlite:") && query.split('&').any(|part| part == "mode=memory");
    is_memory_uri || is_memory_mode
}

fn build_pool_options(options: &DbContextOptions, backend: DbBackend) -> AnyPoolOptions {
    let pool_opts =
        if backend == DbBackend::Sqlite && is_unshared_sqlite_memory(&options.connection_string) {
            AnyPoolOptions::new()
                .max_connections(1)
                .min_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
        } else {
            AnyPoolOptions::new()
                .max_connections(options.max_connections)
                .min_connections(options.min_connections)
        };
    pool_opts.acquire_timeout(Duration::from_secs(options.acquire_timeout_secs))
}

impl Default for DbContextOptions {
    fn default() -> Self {
        Self {
            connection_string: "sqlite::memory:".to_string(),
            // Unshared in-memory SQLite always gets a single connection (see
            // `build_pool_options`), so this only applies to real databases.
            max_connections: 10,
            min_connections: 1,
            acquire_timeout_secs: 30,
            query_tracking_behavior: QueryTrackingBehavior::TrackAll,
        }
    }
}

impl DbContextOptions {
    pub fn new(connection_string: impl Into<String>) -> Self {
        Self {
            connection_string: connection_string.into(),
            ..Default::default()
        }
    }

    /// Sets the default [`QueryTrackingBehavior`] for scoped [`crate::DbContext`] instances.
    pub fn with_query_tracking_behavior(mut self, behavior: QueryTrackingBehavior) -> Self {
        self.query_tracking_behavior = behavior;
        self
    }
}

/// Thread-safe, cloneable database connection pool paired with its [`DbBackend`].
#[derive(Clone)]
pub struct DbPool {
    pool: AnyPool,
    backend: DbBackend,
}

impl DbPool {
    /// Connects lazily using [`DbContextOptions`].
    pub fn connect_lazy(options: &DbContextOptions) -> Result<Self> {
        ensure_drivers();
        let backend = DbBackend::from_connection_string(&options.connection_string);
        let connect_opts: AnyConnectOptions = options
            .connection_string
            .parse()
            .map_err(DataError::Database)?;

        let pool = build_pool_options(options, backend).connect_lazy_with(connect_opts);

        Ok(Self { pool, backend })
    }

    /// Connects eagerly and verifies connectivity.
    pub async fn connect(options: &DbContextOptions) -> Result<Self> {
        ensure_drivers();
        let backend = DbBackend::from_connection_string(&options.connection_string);
        let connect_opts: AnyConnectOptions = options
            .connection_string
            .parse()
            .map_err(DataError::Database)?;

        let pool = build_pool_options(options, backend)
            .connect_with(connect_opts)
            .await?;

        Ok(Self { pool, backend })
    }

    pub fn backend(&self) -> DbBackend {
        self.backend
    }

    pub fn inner(&self) -> &AnyPool {
        &self.pool
    }

    pub async fn execute_raw(&self, sql: &str) -> Result<u64> {
        let res = self.pool.execute(sql).await?;
        Ok(res.rows_affected())
    }

    pub(crate) async fn fetch_all_bound(
        &self,
        sql: &str,
        values: SeaValues,
    ) -> Result<Vec<AnyRow>> {
        let rows = bind_any_query(sql, values).fetch_all(&self.pool).await?;
        Ok(rows)
    }

    pub(crate) async fn fetch_optional_bound(
        &self,
        sql: &str,
        values: SeaValues,
    ) -> Result<Option<AnyRow>> {
        let row = bind_any_query(sql, values)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }
}

pub(crate) fn bind_any_query<'q>(
    sql: &'q str,
    values: SeaValues,
) -> SqlxQuery<'q, Any, AnyArguments<'q>> {
    let mut query = sqlx::query::<Any>(sql);
    for value in values.0 {
        query = match value {
            SeaValue::Bool(v) => query.bind(v),
            SeaValue::TinyInt(v) => query.bind(v.map(i32::from)),
            SeaValue::SmallInt(v) => query.bind(v.map(i32::from)),
            SeaValue::Int(v) => query.bind(v),
            SeaValue::BigInt(v) => query.bind(v),
            SeaValue::TinyUnsigned(v) => query.bind(v.map(i32::from)),
            SeaValue::SmallUnsigned(v) => query.bind(v.map(i32::from)),
            SeaValue::Unsigned(v) => query.bind(v.map(i64::from)),
            SeaValue::BigUnsigned(v) => query.bind(v.map(|n| n as i64)),
            SeaValue::Float(v) => query.bind(v),
            SeaValue::Double(v) => query.bind(v),
            SeaValue::String(v) => query.bind(v.map(|s| *s)),
            SeaValue::Char(v) => query.bind(v.map(|c| c.to_string())),
            SeaValue::Bytes(v) => query.bind(v.map(|b| *b)),
        };
    }
    query
}

pub fn dialect_builder(backend: DbBackend) -> &'static dyn QueryBuilder {
    match backend {
        DbBackend::Sqlite => &SqliteQueryBuilder,
        DbBackend::Postgres => &PostgresQueryBuilder,
        DbBackend::Mysql => &MysqlQueryBuilder,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unshared_sqlite_memory_detection_and_default_pool_sizes() {
        assert!(is_unshared_sqlite_memory("sqlite::memory:"));
        assert!(is_unshared_sqlite_memory(":memory:"));
        assert!(is_unshared_sqlite_memory("sqlite://:memory:"));
        assert!(is_unshared_sqlite_memory("sqlite::memory:?mode=rwc"));
        assert!(is_unshared_sqlite_memory("sqlite://file.db?mode=memory"));

        assert!(!is_unshared_sqlite_memory("sqlite::memory:?cache=shared"));
        assert!(!is_unshared_sqlite_memory(
            "sqlite://file.db?mode=memory&cache=shared"
        ));
        assert!(!is_unshared_sqlite_memory("sqlite://app.db"));
        assert!(!is_unshared_sqlite_memory("postgres://localhost/app"));

        // The default pool size applies to real databases; unshared in-memory SQLite is
        // always served by a single connection, whatever `max_connections` says.
        let effective = |options: &DbContextOptions| {
            let backend = DbBackend::from_connection_string(&options.connection_string);
            build_pool_options(options, backend).get_max_connections()
        };
        assert_eq!(DbContextOptions::default().max_connections, 10);
        assert_eq!(effective(&DbContextOptions::default()), 1);
        assert_eq!(effective(&DbContextOptions::new("sqlite::memory:")), 1);
        assert_eq!(effective(&DbContextOptions::new("sqlite://app.db")), 10);
        assert_eq!(
            effective(&DbContextOptions::new("sqlite::memory:?cache=shared")),
            10
        );
        let configured = DbContextOptions {
            connection_string: "postgres://localhost/app".to_string(),
            ..Default::default()
        };
        assert_eq!(effective(&configured), 10);
    }
}

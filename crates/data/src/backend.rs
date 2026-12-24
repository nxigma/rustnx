use std::marker::PhantomData;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use futures_core::Stream;
#[cfg(feature = "mysql")]
use sea_query::MysqlQueryBuilder;
#[cfg(feature = "postgres")]
use sea_query::PostgresQueryBuilder;
#[cfg(feature = "sqlite")]
use sea_query::SqliteQueryBuilder;
use sea_query::{
    DeleteStatement, InsertStatement, QueryBuilder, SelectStatement, UpdateStatement,
    Value as SeaValue, Values as SeaValues,
};

/// Runs `$body` with `$builder` bound to the sea-query builder of `$backend`. sea-query's
/// builders follow the driver features, so rendering SQL for a backend whose feature is off
/// panics (it is only reachable by asking for that backend explicitly).
macro_rules! with_builder {
    ($backend:expr, |$builder:ident| $body:expr) => {
        match $backend {
            #[cfg(feature = "sqlite")]
            DbBackend::Sqlite => {
                let $builder = SqliteQueryBuilder;
                $body
            }
            #[cfg(feature = "postgres")]
            DbBackend::Postgres => {
                let $builder = PostgresQueryBuilder;
                $body
            }
            #[cfg(feature = "mysql")]
            DbBackend::Mysql => {
                let $builder = MysqlQueryBuilder;
                $body
            }
            #[allow(unreachable_patterns)]
            other => backend_disabled(other),
        }
    };
}

#[cold]
#[track_caller]
#[allow(dead_code)]
fn backend_disabled(backend: DbBackend) -> ! {
    panic!(
        "rendering {} SQL needs the rustnx-data `{}` feature",
        backend.as_str(),
        backend.as_str()
    )
}
use serde::Deserialize;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
use sqlx::Executor;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
use sqlx::Row as _;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
use sqlx::ValueRef as _;
use sqlx::query::Query as SqlxQuery;

use crate::error::{DataError, Result};
use crate::interceptor::SaveChangesInterceptor;
use crate::tracker::QueryTrackingBehavior;

#[cfg(not(all(feature = "sqlite", feature = "postgres", feature = "mysql")))]
fn no_driver_error(backend: DbBackend) -> DataError {
    DataError::Database(sqlx::Error::Configuration(
        format!(
            "database driver `{}` is not enabled; enable the `{}` feature on `rustnx-data`",
            backend.as_str(),
            backend.as_str()
        )
        .into(),
    ))
}

/// Supported SQL database dialects for query generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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
        with_builder!(self, |builder| stmt.build(builder))
    }

    pub(crate) fn build_insert(self, stmt: &InsertStatement) -> (String, SeaValues) {
        with_builder!(self, |builder| stmt.build(builder))
    }

    pub(crate) fn build_update(self, stmt: &UpdateStatement) -> (String, SeaValues) {
        with_builder!(self, |builder| stmt.build(builder))
    }

    pub(crate) fn build_delete(self, stmt: &DeleteStatement) -> (String, SeaValues) {
        with_builder!(self, |builder| stmt.build(builder))
    }

    pub(crate) fn build_table_create(self, stmt: &sea_query::TableCreateStatement) -> String {
        with_builder!(self, |builder| stmt.to_string(builder))
    }

    pub(crate) fn build_table_drop(self, stmt: &sea_query::TableDropStatement) -> String {
        with_builder!(self, |builder| stmt.to_string(builder))
    }
}

/// Configuration options for [`DbPool`] and `DbContext`.
#[derive(Deserialize)]
#[serde(default, bound(deserialize = ""))]
#[non_exhaustive]
pub struct DbContextOptions<T = ()> {
    pub connection_string: String,
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout_secs: u64,
    pub query_tracking_behavior: QueryTrackingBehavior,
    /// SQLite connection pragmas; ignored for other backends.
    pub sqlite: SqliteOptions,
    /// Interceptors added to every context built from these options.
    #[serde(skip)]
    interceptors: Vec<Arc<dyn SaveChangesInterceptor>>,
    #[serde(skip)]
    marker: PhantomData<fn() -> T>,
}

/// SQLite pragmas applied to every new pool connection. `None` keeps the
/// SQLite/sqlx default (`journal_mode = delete`, `synchronous = full`, a 5 s
/// busy timeout). For a file database shared by concurrent requests,
/// `journal_mode = wal` with `synchronous = normal` is the usual choice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SqliteOptions {
    /// `PRAGMA journal_mode`. Persists in the database file once set; an
    /// in-memory database keeps `memory` whatever is requested.
    pub journal_mode: Option<SqliteJournalMode>,
    /// `PRAGMA synchronous` (per connection).
    pub synchronous: Option<SqliteSynchronous>,
    /// `PRAGMA busy_timeout` in milliseconds (per connection): how long a
    /// statement waits for a lock held by another connection.
    pub busy_timeout_ms: Option<u64>,
}

/// SQLite `journal_mode` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqliteJournalMode {
    Delete,
    Truncate,
    Persist,
    Memory,
    Wal,
    Off,
}

/// SQLite `synchronous` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqliteSynchronous {
    Off,
    Normal,
    Full,
    Extra,
}

impl SqliteJournalMode {
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    fn as_sql(self) -> &'static str {
        match self {
            Self::Delete => "DELETE",
            Self::Truncate => "TRUNCATE",
            Self::Persist => "PERSIST",
            Self::Memory => "MEMORY",
            Self::Wal => "WAL",
            Self::Off => "OFF",
        }
    }
}

impl SqliteSynchronous {
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    fn as_sql(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Normal => "NORMAL",
            Self::Full => "FULL",
            Self::Extra => "EXTRA",
        }
    }
}

impl SqliteOptions {
    /// The `PRAGMA` statements to run on a new connection, busy timeout first
    /// so a journal mode change waits for locks instead of failing.
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    fn pragmas(&self) -> Vec<String> {
        let mut pragmas = Vec::new();
        if let Some(ms) = self.busy_timeout_ms {
            pragmas.push(format!("PRAGMA busy_timeout = {ms}"));
        }
        if let Some(mode) = self.journal_mode {
            pragmas.push(format!("PRAGMA journal_mode = {}", mode.as_sql()));
        }
        if let Some(sync) = self.synchronous {
            pragmas.push(format!("PRAGMA synchronous = {}", sync.as_sql()));
        }
        pragmas
    }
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

fn build_pool_size<T, DB: sqlx::Database>(
    options: &DbContextOptions<T>,
    backend: DbBackend,
) -> sqlx::pool::PoolOptions<DB> {
    if backend == DbBackend::Sqlite && is_unshared_sqlite_memory(&options.connection_string) {
        sqlx::pool::PoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
    } else {
        sqlx::pool::PoolOptions::new()
            .max_connections(options.max_connections)
            .min_connections(options.min_connections)
    }
}

#[cfg(feature = "sqlite")]
fn build_sqlite_pool_options<T>(
    options: &DbContextOptions<T>,
) -> sqlx::pool::PoolOptions<sqlx::Sqlite> {
    let pool_opts = build_pool_size::<T, sqlx::Sqlite>(options, DbBackend::Sqlite)
        .acquire_timeout(Duration::from_secs(options.acquire_timeout_secs));
    let pragmas: Arc<[String]> = options.sqlite.pragmas().into();
    if pragmas.is_empty() {
        return pool_opts;
    }
    pool_opts.after_connect(move |conn, _meta| {
        let pragmas = Arc::clone(&pragmas);
        Box::pin(async move {
            for pragma in pragmas.iter() {
                conn.execute(pragma.as_str()).await?;
            }
            Ok(())
        })
    })
}

#[cfg(any(feature = "postgres", feature = "mysql"))]
fn build_network_pool_options<T, DB: sqlx::Database>(
    options: &DbContextOptions<T>,
    backend: DbBackend,
) -> sqlx::pool::PoolOptions<DB> {
    build_pool_size::<T, DB>(options, backend)
        .acquire_timeout(Duration::from_secs(options.acquire_timeout_secs))
}

impl<T> Clone for DbContextOptions<T> {
    fn clone(&self) -> Self {
        Self {
            connection_string: self.connection_string.clone(),
            max_connections: self.max_connections,
            min_connections: self.min_connections,
            acquire_timeout_secs: self.acquire_timeout_secs,
            query_tracking_behavior: self.query_tracking_behavior,
            sqlite: self.sqlite.clone(),
            interceptors: self.interceptors.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> std::fmt::Debug for DbContextOptions<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbContextOptions")
            .field("connection_string", &self.connection_string)
            .field("max_connections", &self.max_connections)
            .field("min_connections", &self.min_connections)
            .field("acquire_timeout_secs", &self.acquire_timeout_secs)
            .field("query_tracking_behavior", &self.query_tracking_behavior)
            .field("sqlite", &self.sqlite)
            .field("interceptors", &self.interceptors.len())
            .finish()
    }
}

impl<T> Default for DbContextOptions<T> {
    fn default() -> Self {
        Self {
            connection_string: "sqlite::memory:".to_string(),
            // Unshared in-memory SQLite always gets a single connection (see
            // `build_pool_options`), so this only applies to real databases.
            max_connections: 10,
            min_connections: 1,
            acquire_timeout_secs: 30,
            query_tracking_behavior: QueryTrackingBehavior::TrackAll,
            sqlite: SqliteOptions::default(),
            interceptors: Vec::new(),
            marker: PhantomData,
        }
    }
}

impl DbContextOptions<()> {
    /// Creates default untyped options.
    #[allow(clippy::should_implement_trait)]
    pub fn default() -> Self {
        <Self as std::default::Default>::default()
    }
}

impl<T> DbContextOptions<T> {
    /// Adds a [`SaveChangesInterceptor`] to every context built from these options; they run
    /// in the order they were added.
    pub fn add_interceptor(&mut self, interceptor: impl SaveChangesInterceptor) -> &mut Self {
        self.interceptors.push(Arc::new(interceptor));
        self
    }

    pub(crate) fn interceptors(&self) -> &[Arc<dyn SaveChangesInterceptor>] {
        &self.interceptors
    }

    pub fn new(connection_string: impl Into<String>) -> Self {
        Self {
            connection_string: connection_string.into(),
            ..Default::default()
        }
    }

    /// Sets the default [`QueryTrackingBehavior`] for scoped [`DbContext`](struct@crate::DbContext) instances.
    pub fn with_query_tracking_behavior(mut self, behavior: QueryTrackingBehavior) -> Self {
        self.query_tracking_behavior = behavior;
        self
    }
}

/// Type-keyed wrapper around a [`DbPool`] for one [`DbContext`](struct@crate::DbContext) type.
pub struct ContextPool<T = ()> {
    pool: DbPool,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Clone for ContextPool<T> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T> std::fmt::Debug for ContextPool<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextPool").finish_non_exhaustive()
    }
}

impl<T> ContextPool<T> {
    /// Wraps `pool` for context type `T`.
    pub fn new(pool: DbPool) -> Self {
        Self {
            pool,
            _marker: PhantomData,
        }
    }

    /// Returns the wrapped pool.
    pub fn pool(&self) -> &DbPool {
        &self.pool
    }

    /// Unwraps the inner pool.
    pub fn into_inner(self) -> DbPool {
        self.pool
    }
}

impl<T> Deref for ContextPool<T> {
    type Target = DbPool;

    fn deref(&self) -> &Self::Target {
        &self.pool
    }
}

pub(crate) type BoxRowStream<'a> = Pin<Box<dyn Stream<Item = Result<DbRow>> + Send + 'a>>;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
struct MapRowStream<S, F> {
    inner: S,
    map: F,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
impl<S, F> Unpin for MapRowStream<S, F> where S: Unpin {}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
impl<S, F, R> Stream for MapRowStream<S, F>
where
    S: Stream<Item = std::result::Result<R, sqlx::Error>> + Unpin,
    F: FnMut(R) -> DbRow,
{
    type Item = Result<DbRow>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(row))) => Poll::Ready(Some(Ok((this.map)(row)))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(DataError::Database(err)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(feature = "sqlite")]
pub trait SqliteDecode<'r>: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite> {}
#[cfg(feature = "sqlite")]
impl<'r, T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>> SqliteDecode<'r> for T {}
#[cfg(not(feature = "sqlite"))]
pub trait SqliteDecode<'r> {}
#[cfg(not(feature = "sqlite"))]
impl<'r, T> SqliteDecode<'r> for T {}

#[cfg(feature = "postgres")]
pub trait PostgresDecode<'r>:
    sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>
{
}
#[cfg(feature = "postgres")]
impl<'r, T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>> PostgresDecode<'r>
    for T
{
}
#[cfg(not(feature = "postgres"))]
pub trait PostgresDecode<'r> {}
#[cfg(not(feature = "postgres"))]
impl<'r, T> PostgresDecode<'r> for T {}

#[cfg(feature = "mysql")]
pub trait MysqlDecode<'r>: sqlx::Decode<'r, sqlx::MySql> + sqlx::Type<sqlx::MySql> {}
#[cfg(feature = "mysql")]
impl<'r, T: sqlx::Decode<'r, sqlx::MySql> + sqlx::Type<sqlx::MySql>> MysqlDecode<'r> for T {}
#[cfg(not(feature = "mysql"))]
pub trait MysqlDecode<'r> {}
#[cfg(not(feature = "mysql"))]
impl<'r, T> MysqlDecode<'r> for T {}

/// Types that can be decoded from any enabled driver's [`DbRow`].
pub trait DbDecode<'r>: SqliteDecode<'r> + PostgresDecode<'r> + MysqlDecode<'r> {}
impl<'r, T: SqliteDecode<'r> + PostgresDecode<'r> + MysqlDecode<'r>> DbDecode<'r> for T {}

/// Column index accepted by [`DbRow::try_get`] (`&str` column name or `usize` position).
pub trait DbColumnIndex: Copy {
    #[cfg(feature = "sqlite")]
    fn try_get_sqlite<'r, T>(
        self,
        row: &'r sqlx::sqlite::SqliteRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>;

    #[cfg(feature = "postgres")]
    fn try_get_postgres<'r, T>(
        self,
        row: &'r sqlx::postgres::PgRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>;

    #[cfg(feature = "mysql")]
    fn try_get_mysql<'r, T>(
        self,
        row: &'r sqlx::mysql::MySqlRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::MySql> + sqlx::Type<sqlx::MySql>;

    #[cfg(feature = "sqlite")]
    fn is_null_sqlite(
        self,
        row: &sqlx::sqlite::SqliteRow,
    ) -> std::result::Result<bool, sqlx::Error>;

    #[cfg(feature = "postgres")]
    fn is_null_postgres(
        self,
        row: &sqlx::postgres::PgRow,
    ) -> std::result::Result<bool, sqlx::Error>;

    #[cfg(feature = "mysql")]
    fn is_null_mysql(self, row: &sqlx::mysql::MySqlRow) -> std::result::Result<bool, sqlx::Error>;
}

impl DbColumnIndex for &str {
    #[cfg(feature = "sqlite")]
    fn try_get_sqlite<'r, T>(
        self,
        row: &'r sqlx::sqlite::SqliteRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
    {
        row.try_get(self)
    }

    #[cfg(feature = "postgres")]
    fn try_get_postgres<'r, T>(
        self,
        row: &'r sqlx::postgres::PgRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
    {
        row.try_get(self)
    }

    #[cfg(feature = "mysql")]
    fn try_get_mysql<'r, T>(
        self,
        row: &'r sqlx::mysql::MySqlRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::MySql> + sqlx::Type<sqlx::MySql>,
    {
        row.try_get(self)
    }

    #[cfg(feature = "sqlite")]
    fn is_null_sqlite(
        self,
        row: &sqlx::sqlite::SqliteRow,
    ) -> std::result::Result<bool, sqlx::Error> {
        Ok(row.try_get_raw(self)?.is_null())
    }

    #[cfg(feature = "postgres")]
    fn is_null_postgres(
        self,
        row: &sqlx::postgres::PgRow,
    ) -> std::result::Result<bool, sqlx::Error> {
        Ok(row.try_get_raw(self)?.is_null())
    }

    #[cfg(feature = "mysql")]
    fn is_null_mysql(self, row: &sqlx::mysql::MySqlRow) -> std::result::Result<bool, sqlx::Error> {
        Ok(row.try_get_raw(self)?.is_null())
    }
}

impl DbColumnIndex for usize {
    #[cfg(feature = "sqlite")]
    fn try_get_sqlite<'r, T>(
        self,
        row: &'r sqlx::sqlite::SqliteRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
    {
        row.try_get(self)
    }

    #[cfg(feature = "postgres")]
    fn try_get_postgres<'r, T>(
        self,
        row: &'r sqlx::postgres::PgRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
    {
        row.try_get(self)
    }

    #[cfg(feature = "mysql")]
    fn try_get_mysql<'r, T>(
        self,
        row: &'r sqlx::mysql::MySqlRow,
    ) -> std::result::Result<T, sqlx::Error>
    where
        T: sqlx::Decode<'r, sqlx::MySql> + sqlx::Type<sqlx::MySql>,
    {
        row.try_get(self)
    }

    #[cfg(feature = "sqlite")]
    fn is_null_sqlite(
        self,
        row: &sqlx::sqlite::SqliteRow,
    ) -> std::result::Result<bool, sqlx::Error> {
        Ok(row.try_get_raw(self)?.is_null())
    }

    #[cfg(feature = "postgres")]
    fn is_null_postgres(
        self,
        row: &sqlx::postgres::PgRow,
    ) -> std::result::Result<bool, sqlx::Error> {
        Ok(row.try_get_raw(self)?.is_null())
    }

    #[cfg(feature = "mysql")]
    fn is_null_mysql(self, row: &sqlx::mysql::MySqlRow) -> std::result::Result<bool, sqlx::Error> {
        Ok(row.try_get_raw(self)?.is_null())
    }
}

/// Driver-dispatched database row returned by queries and passed to [`Entity::from_row`](crate::Entity::from_row).
pub struct DbRow {
    inner: DbRowInner,
}

enum DbRowInner {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::sqlite::SqliteRow),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::postgres::PgRow),
    #[cfg(feature = "mysql")]
    Mysql(sqlx::mysql::MySqlRow),
}

impl DbRow {
    /// Decodes a column by name (`&str`) or 0-based position (`usize`).
    pub fn try_get<'r, T, I>(&'r self, index: I) -> std::result::Result<T, sqlx::Error>
    where
        T: DbDecode<'r>,
        I: DbColumnIndex,
    {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbRowInner::Sqlite(row) => index.try_get_sqlite(row),
            #[cfg(feature = "postgres")]
            DbRowInner::Postgres(row) => index.try_get_postgres(row),
            #[cfg(feature = "mysql")]
            DbRowInner::Mysql(row) => index.try_get_mysql(row),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = index;
                Err(sqlx::Error::Configuration(
                    "no database driver feature enabled".into(),
                ))
            }
        }
    }

    /// Decodes a column by name (`&str`), returning [`DataError`] on failure.
    pub fn get<'r, T>(&'r self, column: &str) -> Result<T>
    where
        T: DbDecode<'r>,
    {
        Ok(self.try_get(column)?)
    }

    /// Decodes a column by 0-based position, returning [`DataError`] on failure.
    pub fn get_at<'r, T>(&'r self, index: usize) -> Result<T>
    where
        T: DbDecode<'r>,
    {
        Ok(self.try_get(index)?)
    }

    /// The column's bytes as the driver sent them, without checking the column's SQL type:
    /// for types RustNX and sqlx do not know, such as PostGIS `geometry` (sent as EWKB).
    /// Used by [`CustomColumnType::decode`](crate::CustomColumnType::decode). `NULL` is an
    /// error; check [`Self::is_null`] first or decode an `Option`.
    pub fn raw_bytes(&self, column: crate::value::ColumnRef<'_>) -> Result<Vec<u8>> {
        use crate::value::ColumnRef;
        let bytes: std::result::Result<Vec<u8>, sqlx::Error> = match (&self.inner, column) {
            #[cfg(feature = "sqlite")]
            (DbRowInner::Sqlite(row), ColumnRef::Name(name)) => row.try_get_unchecked(name),
            #[cfg(feature = "sqlite")]
            (DbRowInner::Sqlite(row), ColumnRef::Index(index)) => row.try_get_unchecked(index),
            #[cfg(feature = "postgres")]
            (DbRowInner::Postgres(row), ColumnRef::Name(name)) => row.try_get_unchecked(name),
            #[cfg(feature = "postgres")]
            (DbRowInner::Postgres(row), ColumnRef::Index(index)) => row.try_get_unchecked(index),
            #[cfg(feature = "mysql")]
            (DbRowInner::Mysql(row), ColumnRef::Name(name)) => row.try_get_unchecked(name),
            #[cfg(feature = "mysql")]
            (DbRowInner::Mysql(row), ColumnRef::Index(index)) => row.try_get_unchecked(index),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = column;
                Err(sqlx::Error::Configuration(
                    "no database driver feature enabled".into(),
                ))
            }
        };
        Ok(bytes?)
    }

    /// Returns `true` when the column at `index` is SQL `NULL`.
    pub fn is_null(&self, index: impl DbColumnIndex) -> Result<bool> {
        let is_null = match &self.inner {
            #[cfg(feature = "sqlite")]
            DbRowInner::Sqlite(row) => index.is_null_sqlite(row)?,
            #[cfg(feature = "postgres")]
            DbRowInner::Postgres(row) => index.is_null_postgres(row)?,
            #[cfg(feature = "mysql")]
            DbRowInner::Mysql(row) => index.is_null_mysql(row)?,
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = index;
                return Err(DataError::Database(sqlx::Error::Configuration(
                    "no database driver feature enabled".into(),
                )));
            }
        };
        Ok(is_null)
    }

    #[cfg(feature = "sqlite")]
    pub fn as_sqlite(&self) -> Option<&sqlx::sqlite::SqliteRow> {
        match &self.inner {
            DbRowInner::Sqlite(row) => Some(row),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[cfg(feature = "postgres")]
    pub fn as_postgres(&self) -> Option<&sqlx::postgres::PgRow> {
        match &self.inner {
            DbRowInner::Postgres(row) => Some(row),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[cfg(feature = "mysql")]
    pub fn as_mysql(&self) -> Option<&sqlx::mysql::MySqlRow> {
        match &self.inner {
            DbRowInner::Mysql(row) => Some(row),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

/// Thread-safe, cloneable database connection pool paired with its [`DbBackend`].
#[derive(Clone)]
pub struct DbPool {
    inner: DbPoolInner,
}

#[derive(Clone)]
enum DbPoolInner {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::SqlitePool),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::PgPool),
    #[cfg(feature = "mysql")]
    Mysql(sqlx::MySqlPool),
}

impl DbPool {
    /// Connects lazily using untyped [`DbContextOptions`].
    pub fn connect_lazy(options: &DbContextOptions) -> Result<Self> {
        Self::connect_lazy_typed(options)
    }

    /// Connects lazily using options for context type `T`.
    pub fn connect_lazy_typed<T>(options: &DbContextOptions<T>) -> Result<Self> {
        let backend = DbBackend::from_connection_string(&options.connection_string);
        match backend {
            DbBackend::Sqlite => {
                #[cfg(feature = "sqlite")]
                {
                    let connect_opts: sqlx::sqlite::SqliteConnectOptions = options
                        .connection_string
                        .parse()
                        .map_err(DataError::Database)?;
                    let pool = build_sqlite_pool_options(options).connect_lazy_with(connect_opts);
                    Ok(Self {
                        inner: DbPoolInner::Sqlite(pool),
                    })
                }
                #[cfg(not(feature = "sqlite"))]
                {
                    Err(no_driver_error(backend))
                }
            }
            DbBackend::Postgres => {
                #[cfg(feature = "postgres")]
                {
                    let connect_opts: sqlx::postgres::PgConnectOptions = options
                        .connection_string
                        .parse()
                        .map_err(DataError::Database)?;
                    let pool = build_network_pool_options::<T, sqlx::Postgres>(options, backend)
                        .connect_lazy_with(connect_opts);
                    Ok(Self {
                        inner: DbPoolInner::Postgres(pool),
                    })
                }
                #[cfg(not(feature = "postgres"))]
                {
                    Err(no_driver_error(backend))
                }
            }
            DbBackend::Mysql => {
                #[cfg(feature = "mysql")]
                {
                    let connect_opts: sqlx::mysql::MySqlConnectOptions = options
                        .connection_string
                        .parse()
                        .map_err(DataError::Database)?;
                    let pool = build_network_pool_options::<T, sqlx::MySql>(options, backend)
                        .connect_lazy_with(connect_opts);
                    Ok(Self {
                        inner: DbPoolInner::Mysql(pool),
                    })
                }
                #[cfg(not(feature = "mysql"))]
                {
                    Err(no_driver_error(backend))
                }
            }
        }
    }

    /// Connects eagerly and verifies connectivity using untyped [`DbContextOptions`].
    pub async fn connect(options: &DbContextOptions) -> Result<Self> {
        Self::connect_typed(options).await
    }

    /// Connects eagerly and verifies connectivity using options for context type `T`.
    pub async fn connect_typed<T>(options: &DbContextOptions<T>) -> Result<Self> {
        let backend = DbBackend::from_connection_string(&options.connection_string);
        match backend {
            DbBackend::Sqlite => {
                #[cfg(feature = "sqlite")]
                {
                    let connect_opts: sqlx::sqlite::SqliteConnectOptions = options
                        .connection_string
                        .parse()
                        .map_err(DataError::Database)?;
                    let pool = build_sqlite_pool_options(options)
                        .connect_with(connect_opts)
                        .await?;
                    Ok(Self {
                        inner: DbPoolInner::Sqlite(pool),
                    })
                }
                #[cfg(not(feature = "sqlite"))]
                {
                    Err(no_driver_error(backend))
                }
            }
            DbBackend::Postgres => {
                #[cfg(feature = "postgres")]
                {
                    let connect_opts: sqlx::postgres::PgConnectOptions = options
                        .connection_string
                        .parse()
                        .map_err(DataError::Database)?;
                    let pool = build_network_pool_options::<T, sqlx::Postgres>(options, backend)
                        .connect_with(connect_opts)
                        .await?;
                    Ok(Self {
                        inner: DbPoolInner::Postgres(pool),
                    })
                }
                #[cfg(not(feature = "postgres"))]
                {
                    Err(no_driver_error(backend))
                }
            }
            DbBackend::Mysql => {
                #[cfg(feature = "mysql")]
                {
                    let connect_opts: sqlx::mysql::MySqlConnectOptions = options
                        .connection_string
                        .parse()
                        .map_err(DataError::Database)?;
                    let pool = build_network_pool_options::<T, sqlx::MySql>(options, backend)
                        .connect_with(connect_opts)
                        .await?;
                    Ok(Self {
                        inner: DbPoolInner::Mysql(pool),
                    })
                }
                #[cfg(not(feature = "mysql"))]
                {
                    Err(no_driver_error(backend))
                }
            }
        }
    }

    pub fn backend(&self) -> DbBackend {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(_) => DbBackend::Sqlite,
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(_) => DbBackend::Postgres,
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(_) => DbBackend::Mysql,
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => unreachable!("DbPool cannot be constructed without a driver feature"),
        }
    }

    /// Returns the underlying SQLite pool when this pool uses SQLite.
    #[cfg(feature = "sqlite")]
    pub fn as_sqlite(&self) -> Option<&sqlx::SqlitePool> {
        match &self.inner {
            DbPoolInner::Sqlite(pool) => Some(pool),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Returns the underlying PostgreSQL pool when this pool uses PostgreSQL.
    #[cfg(feature = "postgres")]
    pub fn as_postgres(&self) -> Option<&sqlx::PgPool> {
        match &self.inner {
            DbPoolInner::Postgres(pool) => Some(pool),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Returns the underlying MySQL pool when this pool uses MySQL.
    #[cfg(feature = "mysql")]
    pub fn as_mysql(&self) -> Option<&sqlx::MySqlPool> {
        match &self.inner {
            DbPoolInner::Mysql(pool) => Some(pool),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Closes all idle and active connections in this pool.
    pub async fn close(&self) {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => pool.close().await,
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => pool.close().await,
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => pool.close().await,
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {}
        }
    }

    pub async fn execute_raw(&self, sql: &str) -> Result<u64> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => Ok(pool.execute(sql).await?.rows_affected()),
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => Ok(pool.execute(sql).await?.rows_affected()),
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => Ok(pool.execute(sql).await?.rows_affected()),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = sql;
                unreachable!()
            }
        }
    }

    pub(crate) async fn execute_bound(&self, sql: &str, values: SeaValues) -> Result<u64> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => Ok(bind_query::<sqlx::Sqlite>(sql, values)
                .execute(pool)
                .await?
                .rows_affected()),
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => Ok(bind_query::<sqlx::Postgres>(sql, values)
                .execute(pool)
                .await?
                .rows_affected()),
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => Ok(bind_query::<sqlx::MySql>(sql, values)
                .execute(pool)
                .await?
                .rows_affected()),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn fetch_all_bound(&self, sql: &str, values: SeaValues) -> Result<Vec<DbRow>> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => {
                let rows = bind_query::<sqlx::Sqlite>(sql, values)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Sqlite(r),
                    })
                    .collect())
            }
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => {
                let rows = bind_query::<sqlx::Postgres>(sql, values)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Postgres(r),
                    })
                    .collect())
            }
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => {
                let rows = bind_query::<sqlx::MySql>(sql, values)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Mysql(r),
                    })
                    .collect())
            }
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn fetch_optional_bound(
        &self,
        sql: &str,
        values: SeaValues,
    ) -> Result<Option<DbRow>> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => {
                let row = bind_query::<sqlx::Sqlite>(sql, values)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Sqlite(r),
                }))
            }
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => {
                let row = bind_query::<sqlx::Postgres>(sql, values)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Postgres(r),
                }))
            }
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => {
                let row = bind_query::<sqlx::MySql>(sql, values)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Mysql(r),
                }))
            }
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) fn fetch_stream_bound<'a>(
        &'a self,
        sql: &'a str,
        values: SeaValues,
    ) -> BoxRowStream<'a> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => Box::pin(MapRowStream {
                inner: bind_query::<sqlx::Sqlite>(sql, values).fetch(pool),
                map: |r| DbRow {
                    inner: DbRowInner::Sqlite(r),
                },
            }),
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => Box::pin(MapRowStream {
                inner: bind_query::<sqlx::Postgres>(sql, values).fetch(pool),
                map: |r| DbRow {
                    inner: DbRowInner::Postgres(r),
                },
            }),
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => Box::pin(MapRowStream {
                inner: bind_query::<sqlx::MySql>(sql, values).fetch(pool),
                map: |r| DbRow {
                    inner: DbRowInner::Mysql(r),
                },
            }),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn begin_transaction(&self) -> Result<DriverTransaction> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => Ok(DriverTransaction::Sqlite(pool.begin().await?)),
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => Ok(DriverTransaction::Postgres(pool.begin().await?)),
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => Ok(DriverTransaction::Mysql(pool.begin().await?)),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => unreachable!(),
        }
    }

    pub(crate) async fn acquire_connection(&self) -> Result<DriverConnection> {
        match &self.inner {
            #[cfg(feature = "sqlite")]
            DbPoolInner::Sqlite(pool) => Ok(DriverConnection::Sqlite(pool.acquire().await?)),
            #[cfg(feature = "postgres")]
            DbPoolInner::Postgres(pool) => Ok(DriverConnection::Postgres(pool.acquire().await?)),
            #[cfg(feature = "mysql")]
            DbPoolInner::Mysql(pool) => Ok(DriverConnection::Mysql(pool.acquire().await?)),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => unreachable!(),
        }
    }
}

pub(crate) enum DriverTransaction {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::Transaction<'static, sqlx::Sqlite>),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::Transaction<'static, sqlx::Postgres>),
    #[cfg(feature = "mysql")]
    Mysql(sqlx::Transaction<'static, sqlx::MySql>),
}

impl DriverTransaction {
    pub(crate) async fn execute_raw(&mut self, sql: &str) -> Result<u64> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => Ok((&mut **tx).execute(sql).await?.rows_affected()),
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => Ok((&mut **tx).execute(sql).await?.rows_affected()),
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => Ok((&mut **tx).execute(sql).await?.rows_affected()),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = sql;
                unreachable!()
            }
        }
    }

    pub(crate) async fn execute_bound(&mut self, sql: &str, values: SeaValues) -> Result<u64> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => Ok(bind_query::<sqlx::Sqlite>(sql, values)
                .execute(&mut **tx)
                .await?
                .rows_affected()),
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => Ok(bind_query::<sqlx::Postgres>(sql, values)
                .execute(&mut **tx)
                .await?
                .rows_affected()),
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => Ok(bind_query::<sqlx::MySql>(sql, values)
                .execute(&mut **tx)
                .await?
                .rows_affected()),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn fetch_all_bound(
        &mut self,
        sql: &str,
        values: SeaValues,
    ) -> Result<Vec<DbRow>> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => {
                let rows = bind_query::<sqlx::Sqlite>(sql, values)
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Sqlite(r),
                    })
                    .collect())
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => {
                let rows = bind_query::<sqlx::Postgres>(sql, values)
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Postgres(r),
                    })
                    .collect())
            }
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => {
                let rows = bind_query::<sqlx::MySql>(sql, values)
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Mysql(r),
                    })
                    .collect())
            }
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn fetch_optional_bound(
        &mut self,
        sql: &str,
        values: SeaValues,
    ) -> Result<Option<DbRow>> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => {
                let row = bind_query::<sqlx::Sqlite>(sql, values)
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Sqlite(r),
                }))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => {
                let row = bind_query::<sqlx::Postgres>(sql, values)
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Postgres(r),
                }))
            }
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => {
                let row = bind_query::<sqlx::MySql>(sql, values)
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Mysql(r),
                }))
            }
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) fn fetch_stream_bound<'a>(
        &'a mut self,
        sql: &'a str,
        values: SeaValues,
    ) -> BoxRowStream<'a> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => Box::pin(MapRowStream {
                inner: bind_query::<sqlx::Sqlite>(sql, values).fetch(&mut **tx),
                map: |r| DbRow {
                    inner: DbRowInner::Sqlite(r),
                },
            }),
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => Box::pin(MapRowStream {
                inner: bind_query::<sqlx::Postgres>(sql, values).fetch(&mut **tx),
                map: |r| DbRow {
                    inner: DbRowInner::Postgres(r),
                },
            }),
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => Box::pin(MapRowStream {
                inner: bind_query::<sqlx::MySql>(sql, values).fetch(&mut **tx),
                map: |r| DbRow {
                    inner: DbRowInner::Mysql(r),
                },
            }),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn commit(self) -> Result<()> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => Ok(tx.commit().await?),
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => Ok(tx.commit().await?),
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => Ok(tx.commit().await?),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => unreachable!(),
        }
    }

    pub(crate) async fn rollback(self) -> Result<()> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(tx) => Ok(tx.rollback().await?),
            #[cfg(feature = "postgres")]
            Self::Postgres(tx) => Ok(tx.rollback().await?),
            #[cfg(feature = "mysql")]
            Self::Mysql(tx) => Ok(tx.rollback().await?),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => unreachable!(),
        }
    }
}

pub(crate) enum DriverConnection {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::pool::PoolConnection<sqlx::Sqlite>),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::pool::PoolConnection<sqlx::Postgres>),
    #[cfg(feature = "mysql")]
    Mysql(sqlx::pool::PoolConnection<sqlx::MySql>),
}

impl DriverConnection {
    pub(crate) async fn execute_raw(&mut self, sql: &str) -> Result<u64> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(conn) => Ok((&mut **conn).execute(sql).await?.rows_affected()),
            #[cfg(feature = "postgres")]
            Self::Postgres(conn) => Ok((&mut **conn).execute(sql).await?.rows_affected()),
            #[cfg(feature = "mysql")]
            Self::Mysql(conn) => Ok((&mut **conn).execute(sql).await?.rows_affected()),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = sql;
                unreachable!()
            }
        }
    }

    pub(crate) async fn execute_bound(&mut self, sql: &str, values: SeaValues) -> Result<u64> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(conn) => Ok(bind_query::<sqlx::Sqlite>(sql, values)
                .execute(&mut **conn)
                .await?
                .rows_affected()),
            #[cfg(feature = "postgres")]
            Self::Postgres(conn) => Ok(bind_query::<sqlx::Postgres>(sql, values)
                .execute(&mut **conn)
                .await?
                .rows_affected()),
            #[cfg(feature = "mysql")]
            Self::Mysql(conn) => Ok(bind_query::<sqlx::MySql>(sql, values)
                .execute(&mut **conn)
                .await?
                .rows_affected()),
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn fetch_optional_raw(&mut self, sql: &str) -> Result<Option<DbRow>> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(conn) => {
                let row = sqlx::query(sql).fetch_optional(&mut **conn).await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Sqlite(r),
                }))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(conn) => {
                let row = sqlx::query(sql).fetch_optional(&mut **conn).await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Postgres(r),
                }))
            }
            #[cfg(feature = "mysql")]
            Self::Mysql(conn) => {
                let row = sqlx::query(sql).fetch_optional(&mut **conn).await?;
                Ok(row.map(|r| DbRow {
                    inner: DbRowInner::Mysql(r),
                }))
            }
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = sql;
                unreachable!()
            }
        }
    }

    pub(crate) async fn fetch_all_bound(
        &mut self,
        sql: &str,
        values: SeaValues,
    ) -> Result<Vec<DbRow>> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(conn) => {
                let rows = bind_query::<sqlx::Sqlite>(sql, values)
                    .fetch_all(&mut **conn)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Sqlite(r),
                    })
                    .collect())
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(conn) => {
                let rows = bind_query::<sqlx::Postgres>(sql, values)
                    .fetch_all(&mut **conn)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Postgres(r),
                    })
                    .collect())
            }
            #[cfg(feature = "mysql")]
            Self::Mysql(conn) => {
                let rows = bind_query::<sqlx::MySql>(sql, values)
                    .fetch_all(&mut **conn)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| DbRow {
                        inner: DbRowInner::Mysql(r),
                    })
                    .collect())
            }
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => {
                let _ = (sql, values);
                unreachable!()
            }
        }
    }

    pub(crate) async fn close(self) -> std::result::Result<(), sqlx::Error> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(conn) => conn.close().await,
            #[cfg(feature = "postgres")]
            Self::Postgres(conn) => conn.close().await,
            #[cfg(feature = "mysql")]
            Self::Mysql(conn) => conn.close().await,
            #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
            _ => Ok(()),
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
macro_rules! bind_common_sea_value {
    ($query:expr, $value:expr, $bind_chrono_fixed:expr, $bind_decimal:expr) => {
        match $value {
            SeaValue::Bool(v) => $query.bind(v),
            SeaValue::TinyInt(v) => $query.bind(v.map(i32::from)),
            SeaValue::SmallInt(v) => $query.bind(v.map(i32::from)),
            SeaValue::Int(v) => $query.bind(v),
            SeaValue::BigInt(v) => $query.bind(v),
            SeaValue::TinyUnsigned(v) => $query.bind(v.map(i32::from)),
            SeaValue::SmallUnsigned(v) => $query.bind(v.map(i32::from)),
            SeaValue::Unsigned(v) => $query.bind(v.map(i64::from)),
            SeaValue::BigUnsigned(v) => $query.bind(v.map(|n| n as i64)),
            SeaValue::Float(v) => $query.bind(v),
            SeaValue::Double(v) => $query.bind(v),
            SeaValue::String(v) => $query.bind(v.map(|s| *s)),
            SeaValue::Char(v) => $query.bind(v.map(|c| c.to_string())),
            SeaValue::Bytes(v) => $query.bind(v.map(|b| *b)),
            #[cfg(feature = "uuid")]
            SeaValue::Uuid(v) => $query.bind(v.map(|u| *u)),
            #[cfg(feature = "chrono")]
            SeaValue::ChronoDate(v) => $query.bind(v.map(|d| *d)),
            #[cfg(feature = "chrono")]
            SeaValue::ChronoTime(v) => $query.bind(v.map(|t| *t)),
            #[cfg(feature = "chrono")]
            SeaValue::ChronoDateTime(v) => $query.bind(v.map(|dt| *dt)),
            #[cfg(feature = "chrono")]
            SeaValue::ChronoDateTimeUtc(v) => $query.bind(v.map(|dt| *dt)),
            #[cfg(feature = "chrono")]
            SeaValue::ChronoDateTimeLocal(v) => $query.bind(v.map(|dt| *dt)),
            #[cfg(feature = "chrono")]
            SeaValue::ChronoDateTimeWithTimeZone(v) => $bind_chrono_fixed($query, v.map(|dt| *dt)),
            #[cfg(feature = "time")]
            SeaValue::TimeDate(v) => $query.bind(v.map(|d| *d)),
            #[cfg(feature = "time")]
            SeaValue::TimeTime(v) => $query.bind(v.map(|t| *t)),
            #[cfg(feature = "time")]
            SeaValue::TimeDateTime(v) => $query.bind(v.map(|dt| *dt)),
            #[cfg(feature = "time")]
            SeaValue::TimeDateTimeWithTimeZone(v) => $query.bind(v.map(|dt| *dt)),
            #[cfg(feature = "decimal")]
            SeaValue::Decimal(v) => $bind_decimal($query, v.map(|d| *d)),
            #[cfg(feature = "json")]
            SeaValue::Json(v) => $query.bind(v.map(|j| *j)),
        }
    };
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
pub(crate) trait BindNative<'q>: sqlx::Database + Sized {
    fn bind_value(
        query: SqlxQuery<'q, Self, Self::Arguments<'q>>,
        value: SeaValue,
    ) -> SqlxQuery<'q, Self, Self::Arguments<'q>>;
}

#[cfg(feature = "sqlite")]
impl<'q> BindNative<'q> for sqlx::Sqlite {
    fn bind_value(
        query: SqlxQuery<'q, Self, Self::Arguments<'q>>,
        value: SeaValue,
    ) -> SqlxQuery<'q, Self, Self::Arguments<'q>> {
        bind_common_sea_value!(
            query,
            value,
            |q: SqlxQuery<'q, Self, Self::Arguments<'q>>,
             v: Option<chrono::DateTime<chrono::FixedOffset>>| {
                q.bind(v.map(|dt| dt.to_rfc3339()))
            },
            |q: SqlxQuery<'q, Self, Self::Arguments<'q>>, v: Option<rust_decimal::Decimal>| {
                q.bind(v.map(|d| d.to_string()))
            }
        )
    }
}

#[cfg(feature = "postgres")]
impl<'q> BindNative<'q> for sqlx::Postgres {
    fn bind_value(
        query: SqlxQuery<'q, Self, Self::Arguments<'q>>,
        value: SeaValue,
    ) -> SqlxQuery<'q, Self, Self::Arguments<'q>> {
        bind_common_sea_value!(
            query,
            value,
            |q: SqlxQuery<'q, Self, Self::Arguments<'q>>,
             v: Option<chrono::DateTime<chrono::FixedOffset>>| q.bind(v),
            |q: SqlxQuery<'q, Self, Self::Arguments<'q>>, v: Option<rust_decimal::Decimal>| q
                .bind(v)
        )
    }
}

#[cfg(feature = "mysql")]
impl<'q> BindNative<'q> for sqlx::MySql {
    fn bind_value(
        query: SqlxQuery<'q, Self, Self::Arguments<'q>>,
        value: SeaValue,
    ) -> SqlxQuery<'q, Self, Self::Arguments<'q>> {
        bind_common_sea_value!(
            query,
            value,
            |q: SqlxQuery<'q, Self, Self::Arguments<'q>>,
             v: Option<chrono::DateTime<chrono::FixedOffset>>| {
                q.bind(v.map(|dt| dt.with_timezone(&chrono::Utc)))
            },
            |q: SqlxQuery<'q, Self, Self::Arguments<'q>>, v: Option<rust_decimal::Decimal>| q
                .bind(v)
        )
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
pub(crate) fn bind_query<'q, DB: BindNative<'q>>(
    sql: &'q str,
    values: SeaValues,
) -> SqlxQuery<'q, DB, DB::Arguments<'q>> {
    let mut query = sqlx::query::<DB>(sql);
    for value in values.0 {
        query = DB::bind_value(query, value);
    }
    query
}

pub fn dialect_builder(backend: DbBackend) -> &'static dyn QueryBuilder {
    match backend {
        #[cfg(feature = "sqlite")]
        DbBackend::Sqlite => &SqliteQueryBuilder,
        #[cfg(feature = "postgres")]
        DbBackend::Postgres => &PostgresQueryBuilder,
        #[cfg(feature = "mysql")]
        DbBackend::Mysql => &MysqlQueryBuilder,
        #[allow(unreachable_patterns)]
        other => backend_disabled(other),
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
        #[cfg(feature = "sqlite")]
        {
            let effective = |options: &DbContextOptions| {
                let backend = DbBackend::from_connection_string(&options.connection_string);
                build_pool_size::<(), sqlx::Sqlite>(options, backend).get_max_connections()
            };
            assert_eq!(DbContextOptions::<()>::default().max_connections, 10);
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
}

//! Raw SQL that still maps to entities, and filters rendered for raw SQL.
//!
//! The fluent API covers most queries; for the rest (window functions, CTEs, vendor
//! syntax) write SQL and keep the model's row mapping, the active transaction, and the
//! same typed filters:
//!
//! ```ignore
//! let filter = Price::DAY.ge(day).and(Price::INSTRUMENT_ID.is_in(ids));
//! let recent = db.prices.query().filter(filter.clone()).to_list().await?;
//!
//! let fragment = db.prices.filter_sql(filter, 1)?;
//! let ranked: Vec<Price> = db
//!     .core()
//!     .sql_query::<Price>(format!(
//!         "SELECT * FROM (SELECT p.*, row_number() OVER (PARTITION BY instrument_id ORDER BY day DESC) AS rn \
//!          FROM prices p WHERE {}) t WHERE rn = 1",
//!         fragment.sql
//!     ))
//!     .bind_all(fragment.params)
//!     .to_list()
//!     .await?;
//! ```

use std::cell::Cell;
use std::marker::PhantomData;

use sea_query::{Expr, Query, Value, Values};

use crate::backend::{DbBackend, DbRow};
use crate::column::ColumnExpr;
use crate::context::{DbContext, fetch_all_bound, fetch_optional_bound};
use crate::entity::Entity;
use crate::error::{DataError, Result};
use crate::interceptor::CommandKind;
use crate::navigation::Scope;
use crate::projection::FromRow;
use crate::query::DbSet;
use crate::value::DbValue;

/// A raw SQL query whose rows map to `T`, started with [`DbContext::sql_query`] or
/// [`DbContext::sql_query_as`].
///
/// Placeholders follow the backend: `$1, $2, ...` on PostgreSQL, `?` on SQLite and MySQL.
/// The query runs inside the active transaction when one is open. Global query filters do
/// not apply, and entities are not tracked.
#[must_use = "a SQL query does nothing until `to_list` or `first_or_default` is awaited"]
pub struct SqlQuery<T> {
    context: DbContext,
    sql: String,
    values: Vec<Value>,
    map: fn(&DbRow) -> Result<T>,
    _marker: PhantomData<fn() -> T>,
}

impl<T> SqlQuery<T> {
    /// Binds the next placeholder.
    pub fn bind(mut self, value: impl Into<Value>) -> Self {
        self.values.push(value.into());
        self
    }

    /// Binds the next placeholder to a mapped value type, including domain types with a
    /// [`ValueConverter`](crate::ValueConverter).
    pub fn bind_value<V: DbValue>(mut self, value: &V) -> Self {
        self.values.push(value.to_value());
        self
    }

    /// Binds several placeholders in order, such as the parameters of a [`SqlFragment`].
    pub fn bind_all(mut self, values: impl IntoIterator<Item = Value>) -> Self {
        self.values.extend(values);
        self
    }

    /// Runs the query and maps every row.
    pub async fn to_list(self) -> Result<Vec<T>> {
        let rows = fetch_all_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &self.sql,
            Values(self.values),
        )
        .await?;
        rows.iter().map(self.map).collect()
    }

    /// Runs the query and maps the first row, if any.
    pub async fn first_or_default(self) -> Result<Option<T>> {
        let row = fetch_optional_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &self.sql,
            Values(self.values),
        )
        .await?;
        row.as_ref().map(self.map).transpose()
    }
}

/// A raw SQL statement without results, started with [`DbContext::sql_execute`].
#[must_use = "a SQL command does nothing until `execute` is awaited"]
pub struct SqlCommand {
    context: DbContext,
    sql: String,
    values: Vec<Value>,
}

impl SqlCommand {
    /// Binds the next placeholder.
    pub fn bind(mut self, value: impl Into<Value>) -> Self {
        self.values.push(value.into());
        self
    }

    /// Binds the next placeholder to a mapped value type.
    pub fn bind_value<V: DbValue>(mut self, value: &V) -> Self {
        self.values.push(value.to_value());
        self
    }

    /// Binds several placeholders in order.
    pub fn bind_all(mut self, values: impl IntoIterator<Item = Value>) -> Self {
        self.values.extend(values);
        self
    }

    /// Runs the statement inside the active transaction, if any, and returns the number of
    /// affected rows. Command interceptors see it as [`CommandKind::Sql`].
    pub async fn execute(self) -> Result<u64> {
        self.context
            .execute_bound(&self.sql, Values(self.values), "", CommandKind::Sql)
            .await
    }
}

/// A filter rendered to SQL by [`DbSet::filter_sql`]: a boolean condition and the values
/// its placeholders take, in order.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SqlFragment {
    /// The condition, without `WHERE`.
    pub sql: String,
    /// Values for the placeholders in `sql`, in order.
    pub params: Vec<Value>,
}

impl DbContext {
    /// Starts a raw SQL query whose rows map to entity `E` with the model's column mapping
    /// (names, value converters, nullability); see [`SqlQuery`]. Select every mapped
    /// column, by name; extra columns are ignored, and a missing one fails with its name.
    pub fn sql_query<E: Entity>(&self, sql: impl Into<String>) -> SqlQuery<E> {
        SqlQuery {
            context: self.clone(),
            sql: sql.into(),
            values: Vec::new(),
            map: E::from_row,
            _marker: PhantomData,
        }
    }

    /// Starts a raw SQL query whose rows map to `T`: a tuple, a scalar, or a
    /// `#[derive(FromRow)]` type, decoded by position (columns in field order).
    pub fn sql_query_as<T: FromRow>(&self, sql: impl Into<String>) -> SqlQuery<T> {
        SqlQuery {
            context: self.clone(),
            sql: sql.into(),
            values: Vec::new(),
            map: <T as FromRow>::from_row,
            _marker: PhantomData,
        }
    }

    /// Starts a raw SQL statement with bound values, such as an `UPDATE` the fluent API
    /// cannot express; see [`SqlCommand`].
    pub fn sql_execute(&self, sql: impl Into<String>) -> SqlCommand {
        SqlCommand {
            context: self.clone(),
            sql: sql.into(),
            values: Vec::new(),
        }
    }

    /// The PostgreSQL pool, for code that needs sqlx directly. Fails with
    /// [`DataError::UnsupportedBackend`] on another backend.
    ///
    /// Statements sent through the pool do not join a transaction opened with
    /// [`DbContext::begin_transaction`]; prefer [`DbContext::sql_query`] inside one.
    #[cfg(feature = "postgres")]
    pub fn postgres(&self) -> Result<&sqlx::PgPool> {
        self.inner
            .pool
            .as_postgres()
            .ok_or_else(|| self.unsupported("postgres()"))
    }

    /// The MySQL pool; see [`DbContext::postgres`].
    #[cfg(feature = "mysql")]
    pub fn mysql(&self) -> Result<&sqlx::MySqlPool> {
        self.inner
            .pool
            .as_mysql()
            .ok_or_else(|| self.unsupported("mysql()"))
    }

    /// The SQLite pool; see [`DbContext::postgres`].
    #[cfg(feature = "sqlite")]
    pub fn sqlite(&self) -> Result<&sqlx::SqlitePool> {
        self.inner
            .pool
            .as_sqlite()
            .ok_or_else(|| self.unsupported("sqlite()"))
    }

    #[allow(dead_code)]
    fn unsupported(&self, feature: &'static str) -> DataError {
        DataError::UnsupportedBackend {
            backend: self.inner.pool.backend(),
            feature,
        }
    }
}

impl<E: Entity> DbSet<E> {
    /// Renders `filter` to a SQL condition for raw SQL, so one filter serves the fluent
    /// API and hand-written queries. PostgreSQL placeholders are numbered from
    /// `first_param` (`$first_param`, ...); SQLite and MySQL use `?` and ignore it.
    ///
    /// Columns are written unqualified (`"day"`), so the fragment fits `FROM prices` and
    /// `FROM prices p`. Navigation filters render as correlated subqueries that refer to the
    /// table by name: use them with `FROM <table>` without an alias. The model's global
    /// query filters are not added; values are always parameters, never inlined.
    pub fn filter_sql(&self, filter: ColumnExpr<E>, first_param: usize) -> Result<SqlFragment> {
        let context = self.context_ref();
        let backend = context.inner.pool.backend();
        let values = context.inner.filter_values.snapshot();
        let aliases = Cell::new(0);
        let scope = Scope::root(backend, context.model(), &values, true, &aliases);
        let condition = filter.into_node().resolve(&scope)?;
        let mut select = Query::select();
        select.expr(Expr::cust("1")).and_where(condition);
        let (sql, params) = backend.build_select(&select);
        let sql = sql
            .strip_prefix("SELECT 1 WHERE ")
            .ok_or_else(|| DataError::InvalidEntity(format!("unexpected filter SQL: {sql}")))?;
        let sql = if backend == DbBackend::Postgres {
            renumber_placeholders(sql, first_param.max(1))
        } else {
            sql.to_string()
        };
        Ok(SqlFragment {
            sql,
            params: params.0,
        })
    }
}

/// Shifts PostgreSQL placeholders so `$1` becomes `$first`, outside quoted text.
fn renumber_placeholders(sql: &str, first: usize) -> String {
    let mut out = String::with_capacity(sql.len() + 8);
    let mut chars = sql.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match quote {
            Some(open) => {
                out.push(c);
                if c == open {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                out.push(c);
            }
            None if c == '$' && chars.peek().is_some_and(char::is_ascii_digit) => {
                let mut digits = String::new();
                while let Some(d) = chars.peek().copied().filter(char::is_ascii_digit) {
                    digits.push(d);
                    chars.next();
                }
                let number: usize = digits.parse().unwrap_or(1);
                out.push('$');
                out.push_str(&(number + first - 1).to_string());
            }
            None => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::renumber_placeholders;

    #[test]
    fn renumbers_placeholders_outside_quotes() {
        assert_eq!(
            renumber_placeholders(r#""a$1" = $1 AND 'x$2' <> $2 AND "b" IN ($3, $10)"#, 3),
            r#""a$1" = $3 AND 'x$2' <> $4 AND "b" IN ($5, $12)"#
        );
        assert_eq!(renumber_placeholders("$1", 1), "$1");
    }
}

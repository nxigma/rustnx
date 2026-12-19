use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use sea_query::{Expr, Order, Query, SelectStatement};
use sqlx::Row;

use crate::column::{Column, ColumnExpr};
use crate::context::{DbContext, RowStream, fetch_all_bound, fetch_optional_bound, stream_bound};
use crate::entity::{Entity, col};
use crate::error::{DataError, Result};
use crate::projection::{Projection, SelectExpression};

/// Typed set of [`Entity`] records within a [`DbContext`](struct@crate::DbContext).
pub struct DbSet<E: Entity> {
    context: DbContext,
    default_tracking: bool,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> Clone for DbSet<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            default_tracking: self.default_tracking,
            _marker: PhantomData,
        }
    }
}

impl<E: Entity> DbSet<E> {
    pub(crate) fn new(context: DbContext, default_tracking: bool) -> Self {
        Self {
            context,
            default_tracking,
            _marker: PhantomData,
        }
    }

    /// Returns the context handle shared by this set.
    pub fn context(&self) -> &DbContext {
        &self.context
    }

    /// Alias for [`DbSet::context`].
    pub fn core(&self) -> &DbContext {
        &self.context
    }

    /// Starts a fluent query over `E`.
    pub fn query(&self) -> DbQuery<E> {
        let mut select = Query::select();
        select
            .columns(E::columns().iter().map(|c| col(c)))
            .from(col(E::TABLE_NAME));

        DbQuery {
            context: self.context.clone(),
            select,
            tracking: self.default_tracking,
            validation_error: None,
            _marker: PhantomData,
        }
    }

    /// Starts a fluent query over `E` with change tracking disabled.
    pub fn as_no_tracking(&self) -> DbQuery<E> {
        self.query().as_no_tracking()
    }

    /// Starts a fluent query over `E` with change tracking enabled.
    pub fn as_tracking(&self) -> DbQuery<E> {
        self.query().as_tracking()
    }

    /// Finds an entity by primary key without attaching it to [`crate::ChangeTracker`].
    pub async fn find_no_tracking(&self, key: E::Key) -> Result<Option<E>> {
        apply_key_filter(self.query().as_no_tracking(), &key)
            .first_or_default()
            .await
    }

    /// Finds an entity by primary key and attaches it to the change tracker if found.
    pub async fn find(&self, key: E::Key) -> Result<Option<E>> {
        apply_key_filter(self.query(), &key)
            .first_or_default()
            .await
    }

    /// Loads all entities in this set.
    pub async fn to_list(&self) -> Result<Vec<E>> {
        self.query().to_list().await
    }

    /// Counts all entities in this set.
    pub async fn count(&self) -> Result<i64> {
        self.query().count().await
    }

    /// Marks an entity as `Added` in the change tracker.
    pub fn add(&self, entity: &E) {
        self.context
            .inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .add(entity);
    }

    /// Marks an entity as `Modified` in the change tracker.
    pub fn update(&self, entity: &E) {
        self.context
            .inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .update(entity);
    }

    /// Marks an entity as `Deleted` in the change tracker.
    pub fn remove(&self, entity: &E) {
        self.context
            .inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(entity);
    }

    /// Marks an entity by primary key as `Deleted` in the change tracker.
    pub fn remove_by_key(&self, key: &E::Key) {
        self.context
            .inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove_by_key::<E>(key);
    }
}

fn apply_key_filter<E: Entity>(mut query: DbQuery<E>, key: &E::Key) -> DbQuery<E> {
    let columns = E::key_columns();
    let values = E::key_values(key);
    for (column, value) in columns.into_iter().zip(values) {
        query = query.filter(ColumnExpr::<E>::from(Expr::col(col(column)).eq(value)));
    }
    query
}

/// Fluent LINQ-like query builder over a [`DbSet`].
pub struct DbQuery<E: Entity> {
    context: DbContext,
    select: SelectStatement,
    tracking: bool,
    validation_error: Option<String>,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> Clone for DbQuery<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            select: self.select.clone(),
            tracking: self.tracking,
            validation_error: self.validation_error.clone(),
            _marker: PhantomData,
        }
    }
}

fn validate_mapped_column<E: Entity>(column: &str) -> Result<()> {
    if E::columns().contains(&column) {
        return Ok(());
    }
    Err(DataError::InvalidEntity(format!(
        "column '{column}' is not mapped on entity table '{}'",
        E::TABLE_NAME
    )))
}

fn record_validation_error<E: Entity>(validation_error: &mut Option<String>, column: &str) {
    if validation_error.is_some() {
        return;
    }
    if let Err(err) = validate_mapped_column::<E>(column) {
        *validation_error = Some(match err {
            DataError::InvalidEntity(message) => message,
            other => other.to_string(),
        });
    }
}

fn push_order<E: Entity>(
    select: &mut SelectStatement,
    validation_error: &mut Option<String>,
    column: Column<E, impl Sized>,
    order: Order,
) {
    let name = column.name();
    if validate_mapped_column::<E>(name).is_ok() {
        select.order_by(col(name), order);
    } else {
        record_validation_error::<E>(validation_error, name);
    }
}

fn push_try_order<E: Entity>(
    select: &mut SelectStatement,
    column: &str,
    order: Order,
) -> Result<()> {
    validate_mapped_column::<E>(column)?;
    select.order_by(col(column), order);
    Ok(())
}

impl<E: Entity> DbQuery<E> {
    /// Adds a typed `WHERE` predicate (combined with `AND`).
    pub fn filter(mut self, expr: impl Into<ColumnExpr<E>>) -> Self {
        self.select.and_where(expr.into().into_simple_expr());
        self
    }

    /// Adds an ascending `ORDER BY` clause for a mapped typed column.
    pub fn order_by<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a descending `ORDER BY` clause for a mapped typed column.
    pub fn order_by_desc<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a subsequent ascending `ORDER BY` column.
    pub fn then_by<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a subsequent descending `ORDER BY` column.
    pub fn then_by_desc<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a validated raw `ORDER BY` clause for a mapped column name.
    pub fn try_order_by(mut self, column: &str, order: Order) -> Result<Self> {
        push_try_order::<E>(&mut self.select, column, order)?;
        Ok(self)
    }

    /// Adds a typed `GROUP BY` column.
    pub fn group_by<T>(mut self, column: Column<E, T>) -> Self {
        let name = column.name();
        if validate_mapped_column::<E>(name).is_ok() {
            self.select.group_by_col(col(name));
        } else {
            record_validation_error::<E>(&mut self.validation_error, name);
        }
        self
    }

    /// Adds a typed `HAVING` predicate (combined with `AND`).
    pub fn having(mut self, expr: impl Into<ColumnExpr<E>>) -> Self {
        self.select.and_having(expr.into().into_simple_expr());
        self
    }

    /// Projects the query through typed columns and aggregate expressions.
    pub fn select(self, selection: impl SelectExpression<E>) -> DbSelectQuery<E> {
        let mut select = self.select;
        select.clear_selects();
        for expr in selection.selection_exprs() {
            select.expr(expr);
        }
        DbSelectQuery {
            context: self.context,
            select,
            tracking: self.tracking,
            validation_error: self.validation_error,
            _marker: PhantomData,
        }
    }

    /// Sets `OFFSET`.
    pub fn skip(mut self, offset: u64) -> Self {
        self.select.offset(offset);
        self
    }

    /// Sets `LIMIT`.
    pub fn take(mut self, limit: u64) -> Self {
        self.select.limit(limit);
        self
    }

    /// Disables attaching loaded entities to [`crate::ChangeTracker`].
    pub fn as_no_tracking(mut self) -> Self {
        self.tracking = false;
        self
    }

    /// Enables attaching loaded entities to [`crate::ChangeTracker`].
    pub fn as_tracking(mut self) -> Self {
        self.tracking = true;
        self
    }

    /// Executes the query and returns all matching entities.
    pub async fn to_list(self) -> Result<Vec<E>> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let rows = fetch_all_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &sql,
            values,
        )
        .await?;
        let mut results = Vec::with_capacity(rows.len());
        for row in &rows {
            results.push(E::from_row(row)?);
        }

        if self.tracking && !results.is_empty() {
            let mut tracker = self
                .context
                .inner
                .tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for entity in &results {
                tracker.attach_unchanged(entity);
            }
        }

        Ok(results)
    }

    /// Executes the query and returns the first matching entity, if any.
    pub async fn first_or_default(mut self) -> Result<Option<E>> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        self.select.limit(1);
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let Some(row) = fetch_optional_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &sql,
            values,
        )
        .await?
        else {
            return Ok(None);
        };
        let entity = E::from_row(&row)?;
        if self.tracking {
            self.context
                .inner
                .tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .attach_unchanged(&entity);
        }
        Ok(Some(entity))
    }

    /// Executes a `COUNT(*)` query for the current filter.
    pub async fn count(mut self) -> Result<i64> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        self.select.clear_selects();
        self.select.clear_order_by();
        self.select.expr(Expr::col(sea_query::Asterisk).count());
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let row = fetch_optional_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &sql,
            values,
        )
        .await?;
        match row {
            Some(r) => Ok(r.try_get::<i64, _>(0)?),
            None => Ok(0),
        }
    }

    /// Returns `true` if at least one matching row exists.
    pub async fn any(self) -> Result<bool> {
        Ok(self.count().await? > 0)
    }

    /// Streams matching entities as rows arrive (EF Core `AsAsyncEnumerable`).
    ///
    /// Rows are read incrementally instead of being collected first; see `to_list` for the
    /// buffered form. Tracked queries attach each entity as it is yielded. Nothing runs until
    /// the stream is polled, and dropping it stops the query.
    pub fn stream(self) -> impl Stream<Item = Result<E>> + Send + 'static {
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let tracking = self.tracking;
        let decode_context = self.context.clone();
        let stream = stream_bound(self.context, sql, values, move |row| {
            let entity = E::from_row(row)?;
            if tracking {
                decode_context
                    .inner
                    .tracker
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .attach_unchanged(&entity);
            }
            Ok(entity)
        });
        ValidatedStream::new(self.validation_error, stream)
    }

    /// Returns the SQL this query sends to the database (EF Core `ToQueryString`), with
    /// placeholders for bound values.
    pub fn to_query_string(&self) -> String {
        self.context
            .inner
            .pool
            .backend()
            .build_select(&self.select)
            .0
    }
}

/// Query builder for [`Projection`] outputs such as tuples and `#[derive(FromRow)]` DTOs.
pub struct DbSelectQuery<E: Entity> {
    context: DbContext,
    select: SelectStatement,
    tracking: bool,
    validation_error: Option<String>,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> Clone for DbSelectQuery<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            select: self.select.clone(),
            tracking: self.tracking,
            validation_error: self.validation_error.clone(),
            _marker: PhantomData,
        }
    }
}

impl<E: Entity> DbSelectQuery<E> {
    /// Adds a typed `WHERE` predicate (combined with `AND`).
    pub fn filter(mut self, expr: impl Into<ColumnExpr<E>>) -> Self {
        self.select.and_where(expr.into().into_simple_expr());
        self
    }

    /// Adds an ascending `ORDER BY` clause for a mapped typed column.
    pub fn order_by<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a descending `ORDER BY` clause for a mapped typed column.
    pub fn order_by_desc<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a subsequent ascending `ORDER BY` column.
    pub fn then_by<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a subsequent descending `ORDER BY` column.
    pub fn then_by_desc<T>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a typed `GROUP BY` column.
    pub fn group_by<T>(mut self, column: Column<E, T>) -> Self {
        let name = column.name();
        if validate_mapped_column::<E>(name).is_ok() {
            self.select.group_by_col(col(name));
        } else {
            record_validation_error::<E>(&mut self.validation_error, name);
        }
        self
    }

    /// Adds a typed `HAVING` predicate (combined with `AND`).
    pub fn having(mut self, expr: impl Into<ColumnExpr<E>>) -> Self {
        self.select.and_having(expr.into().into_simple_expr());
        self
    }

    /// Sets `OFFSET`.
    pub fn skip(mut self, offset: u64) -> Self {
        self.select.offset(offset);
        self
    }

    /// Sets `LIMIT`.
    pub fn take(mut self, limit: u64) -> Self {
        self.select.limit(limit);
        self
    }

    /// Executes the projection and returns all matching rows.
    pub async fn to_list<P: Projection>(self) -> Result<Vec<P>> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let rows = fetch_all_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &sql,
            values,
        )
        .await?;
        let mut results = Vec::with_capacity(rows.len());
        for row in &rows {
            results.push(P::from_projected_row(row, 0)?);
        }
        Ok(results)
    }

    /// Executes the projection and returns the first matching row, if any.
    pub async fn first_or_default<P: Projection>(mut self) -> Result<Option<P>> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        self.select.limit(1);
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let Some(row) = fetch_optional_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &sql,
            values,
        )
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(P::from_projected_row(&row, 0)?))
    }

    /// Streams projected rows as they arrive; see [`DbQuery::stream`].
    pub fn stream<P>(self) -> impl Stream<Item = Result<P>> + Send + 'static
    where
        P: Projection + Send + 'static,
    {
        let (sql, values) = self.context.inner.pool.backend().build_select(&self.select);
        let stream = stream_bound(self.context, sql, values, |row| {
            P::from_projected_row(row, 0)
        });
        ValidatedStream::new(self.validation_error, stream)
    }

    /// Returns the SQL this projection sends to the database, with placeholders for bound
    /// values.
    pub fn to_query_string(&self) -> String {
        self.context
            .inner
            .pool
            .backend()
            .build_select(&self.select)
            .0
    }
}

/// Yields a recorded validation error once instead of running the query.
struct ValidatedStream<T> {
    error: Option<String>,
    inner: Option<RowStream<T>>,
}

impl<T> ValidatedStream<T> {
    fn new(error: Option<String>, inner: RowStream<T>) -> Self {
        match error {
            Some(error) => Self {
                error: Some(error),
                inner: None,
            },
            None => Self {
                error: None,
                inner: Some(inner),
            },
        }
    }
}

impl<T> Stream for ValidatedStream<T> {
    type Item = Result<T>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(error) = this.error.take() {
            return Poll::Ready(Some(Err(DataError::InvalidEntity(error))));
        }
        match this.inner.as_mut() {
            Some(inner) => Pin::new(inner).poll_next(cx),
            None => Poll::Ready(None),
        }
    }
}

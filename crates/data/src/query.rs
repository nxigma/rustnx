use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use sea_query::{Expr, OnConflict, Order, Query, SelectStatement, SimpleExpr};

use crate::column::{Column, ColumnExpr};
use crate::context::{DbContext, RowStream, fetch_all_bound, fetch_optional_bound, stream_bound};
use crate::entity::{Entity, col};
use crate::error::{DataError, Result};
use crate::interceptor::CommandKind;
use crate::projection::{Projection, SelectExpression};
use crate::value::{ColumnInput, DbValue};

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
            filters: Vec::new(),
            unsupported_for_bulk: None,
            apply_query_filters: true,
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

    /// Inserts `entity`, or updates every non-key column when a row with the same primary
    /// key exists (`ON CONFLICT ... DO UPDATE` on SQLite and PostgreSQL, `ON DUPLICATE KEY
    /// UPDATE` on MySQL). Returns the number of rows affected as reported by the database.
    ///
    /// Runs immediately, inside the active transaction if one is open, and does not touch
    /// the change tracker.
    pub async fn upsert(&self, entity: &E) -> Result<u64> {
        self.upsert_many(std::slice::from_ref(entity)).await
    }

    /// Upserts several entities in one statement; see [`DbSet::upsert`].
    pub async fn upsert_many(&self, entities: &[E]) -> Result<u64> {
        if entities.is_empty() {
            return Ok(0);
        }
        let backend = self.context.inner.pool.backend();
        let stmt = upsert_statement(entities, backend)?;
        let (sql, values) = backend.build_insert(&stmt);
        self.context
            .execute_bound(&sql, values, E::TABLE_NAME, CommandKind::Upsert)
            .await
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

fn upsert_statement<E: Entity>(
    entities: &[E],
    backend: crate::backend::DbBackend,
) -> Result<sea_query::InsertStatement> {
    let key_columns = E::key_columns();
    let update_columns: Vec<_> = E::columns()
        .iter()
        .filter(|column| !key_columns.contains(column))
        .map(|column| col(column))
        .collect();
    let mut on_conflict = OnConflict::columns(key_columns.iter().map(|column| col(column)));
    if update_columns.is_empty() {
        if backend == crate::backend::DbBackend::Mysql {
            if let Some(first_key) = key_columns.first() {
                // MySQL rejects `ON DUPLICATE KEY IGNORE` from sea-query's `do_nothing()`.
                // Updating the key to its own value is a no-op that preserves existing rows.
                on_conflict.update_columns([col(first_key)]);
            }
        } else {
            on_conflict.do_nothing();
        }
    } else {
        on_conflict.update_columns(update_columns);
    }

    let mut stmt = Query::insert();
    stmt.into_table(col(E::TABLE_NAME))
        .columns(E::columns().iter().map(|column| col(column)));
    for entity in entities {
        stmt.values(entity.to_values().into_iter().map(SimpleExpr::from))
            .map_err(|err| DataError::InvalidEntity(err.to_string()))?;
    }
    stmt.on_conflict(on_conflict);
    Ok(stmt)
}

/// Column assignments for [`DbQuery::execute_update`] (EF Core `SetProperty`).
pub struct UpdateSetters<E: Entity> {
    assignments: Vec<(&'static str, sea_query::Value)>,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> UpdateSetters<E> {
    /// Sets `column` to `value` for every matching row.
    pub fn set<T: ColumnInput>(
        &mut self,
        column: Column<E, T>,
        value: impl Into<T::Input>,
    ) -> &mut Self {
        self.assignments
            .push((column.name(), T::input_to_value(value.into())));
        self
    }
}

/// Fluent LINQ-like query builder over a [`DbSet`].
pub struct DbQuery<E: Entity> {
    context: DbContext,
    select: SelectStatement,
    tracking: bool,
    validation_error: Option<String>,
    /// `WHERE` predicates, kept for set-based `execute_update` / `execute_delete`.
    filters: Vec<SimpleExpr>,
    /// The first clause set-based operations cannot honor (`skip`, `take`, `group_by`, ...).
    unsupported_for_bulk: Option<&'static str>,
    /// Whether the model's global query filters apply (see `ignore_query_filters`).
    apply_query_filters: bool,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> Clone for DbQuery<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            select: self.select.clone(),
            tracking: self.tracking,
            validation_error: self.validation_error.clone(),
            filters: self.filters.clone(),
            unsupported_for_bulk: self.unsupported_for_bulk,
            apply_query_filters: self.apply_query_filters,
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
    column: Column<E, impl DbValue>,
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
        let expr = expr.into().into_simple_expr();
        self.filters.push(expr.clone());
        self.select.and_where(expr);
        self
    }

    /// Adds an ascending `ORDER BY` clause for a mapped typed column.
    pub fn order_by<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a descending `ORDER BY` clause for a mapped typed column.
    pub fn order_by_desc<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a subsequent ascending `ORDER BY` column.
    pub fn then_by<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a subsequent descending `ORDER BY` column.
    pub fn then_by_desc<T: DbValue>(mut self, column: Column<E, T>) -> Self {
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
    pub fn group_by<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        self.unsupported_for_bulk.get_or_insert("group_by");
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
        self.unsupported_for_bulk.get_or_insert("having");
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
            apply_query_filters: self.apply_query_filters,
            _marker: PhantomData,
        }
    }

    /// Skips the model's global query filters for this query (EF Core
    /// `IgnoreQueryFilters`), for example to list soft-deleted rows.
    pub fn ignore_query_filters(mut self) -> Self {
        self.apply_query_filters = false;
        self
    }

    /// Sets `OFFSET`.
    pub fn skip(mut self, offset: u64) -> Self {
        self.unsupported_for_bulk.get_or_insert("skip");
        self.select.offset(offset);
        self
    }

    /// Sets `LIMIT`.
    pub fn take(mut self, limit: u64) -> Self {
        self.unsupported_for_bulk.get_or_insert("take");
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
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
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
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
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
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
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
        let (select, error) = prepare_stream::<E>(
            &self.context,
            &self.select,
            self.apply_query_filters,
            self.validation_error,
        );
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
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
        ValidatedStream::new(error, stream)
    }

    /// Deletes every row matching the query's filters in one `DELETE` statement, without
    /// loading entities (EF Core `ExecuteDelete`). Returns the number of rows deleted.
    ///
    /// Runs immediately, inside the active transaction if one is open. Tracked entities are
    /// not updated. Only `filter` is honored: `skip`, `take`, `group_by`, and `having` are
    /// rejected with [`DataError::InvalidEntity`].
    pub async fn execute_delete(self) -> Result<u64> {
        self.check_bulk("execute_delete")?;
        let global = global_filters::<E>(&self.context, self.apply_query_filters)?;
        let mut stmt = Query::delete();
        stmt.from_table(col(E::TABLE_NAME));
        for filter in self.filters.into_iter().chain(global) {
            stmt.and_where(filter);
        }
        let (sql, values) = self.context.inner.pool.backend().build_delete(&stmt);
        self.context
            .execute_bound(&sql, values, E::TABLE_NAME, CommandKind::ExecuteDelete)
            .await
    }

    /// Updates every row matching the query's filters in one `UPDATE` statement, without
    /// loading entities (EF Core `ExecuteUpdate`). Returns the number of rows updated.
    ///
    /// ```ignore
    /// let archived = db.orders.query()
    ///     .filter(Order::STATUS.eq("cancelled"))
    ///     .execute_update(|s| {
    ///         s.set(Order::STATUS, "archived").set(Order::NOTE, None::<String>);
    ///     })
    ///     .await?;
    /// ```
    ///
    /// The same rules as [`DbQuery::execute_delete`] apply; at least one `set` is required.
    pub async fn execute_update(self, setters: impl FnOnce(&mut UpdateSetters<E>)) -> Result<u64> {
        self.check_bulk("execute_update")?;
        let mut builder = UpdateSetters {
            assignments: Vec::new(),
            _marker: PhantomData,
        };
        setters(&mut builder);
        if builder.assignments.is_empty() {
            return Err(DataError::InvalidEntity(
                "execute_update needs at least one set() assignment".to_string(),
            ));
        }
        let global = global_filters::<E>(&self.context, self.apply_query_filters)?;
        let mut stmt = Query::update();
        stmt.table(col(E::TABLE_NAME));
        for (column, value) in builder.assignments {
            stmt.value(col(column), value);
        }
        for filter in self.filters.into_iter().chain(global) {
            stmt.and_where(filter);
        }
        let (sql, values) = self.context.inner.pool.backend().build_update(&stmt);
        self.context
            .execute_bound(&sql, values, E::TABLE_NAME, CommandKind::ExecuteUpdate)
            .await
    }

    fn check_bulk(&self, operation: &str) -> Result<()> {
        if let Some(err) = &self.validation_error {
            return Err(DataError::InvalidEntity(err.clone()));
        }
        if let Some(clause) = self.unsupported_for_bulk {
            return Err(DataError::InvalidEntity(format!(
                "{operation} supports filter() only; remove {clause}()"
            )));
        }
        Ok(())
    }

    /// Returns the SQL this query sends to the database (EF Core `ToQueryString`), with
    /// placeholders for bound values.
    ///
    /// Includes the model's global query filters; fails when a filter cannot be evaluated
    /// (for example a missing filter value).
    pub fn to_query_string(&self) -> Result<String> {
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        Ok(self.context.inner.pool.backend().build_select(&select).0)
    }
}

/// Query builder for [`Projection`] outputs such as tuples and `#[derive(FromRow)]` DTOs.
pub struct DbSelectQuery<E: Entity> {
    context: DbContext,
    select: SelectStatement,
    tracking: bool,
    validation_error: Option<String>,
    apply_query_filters: bool,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> Clone for DbSelectQuery<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            select: self.select.clone(),
            tracking: self.tracking,
            validation_error: self.validation_error.clone(),
            apply_query_filters: self.apply_query_filters,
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
    pub fn order_by<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a descending `ORDER BY` clause for a mapped typed column.
    pub fn order_by_desc<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a subsequent ascending `ORDER BY` column.
    pub fn then_by<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Asc,
        );
        self
    }

    /// Adds a subsequent descending `ORDER BY` column.
    pub fn then_by_desc<T: DbValue>(mut self, column: Column<E, T>) -> Self {
        push_order(
            &mut self.select,
            &mut self.validation_error,
            column,
            Order::Desc,
        );
        self
    }

    /// Adds a typed `GROUP BY` column.
    pub fn group_by<T: DbValue>(mut self, column: Column<E, T>) -> Self {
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

    /// Skips the model's global query filters for this query (EF Core
    /// `IgnoreQueryFilters`), for example to list soft-deleted rows.
    pub fn ignore_query_filters(mut self) -> Self {
        self.apply_query_filters = false;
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
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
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
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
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
        let (select, error) = prepare_stream::<E>(
            &self.context,
            &self.select,
            self.apply_query_filters,
            self.validation_error,
        );
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
        let stream = stream_bound(self.context, sql, values, |row| {
            P::from_projected_row(row, 0)
        });
        ValidatedStream::new(error, stream)
    }

    /// Returns the SQL this projection sends to the database, with placeholders for bound
    /// values.
    ///
    /// Includes the model's global query filters; fails when a filter cannot be evaluated
    /// (for example a missing filter value).
    pub fn to_query_string(&self) -> Result<String> {
        let select = filtered_select::<E>(&self.context, &self.select, self.apply_query_filters)?;
        Ok(self.context.inner.pool.backend().build_select(&select).0)
    }
}

/// Evaluates the model's global query filters for `E` on `context`.
fn global_filters<E: Entity>(context: &DbContext, apply: bool) -> Result<Vec<SimpleExpr>> {
    if !apply {
        return Ok(Vec::new());
    }
    let Some(model) = context.model() else {
        return Ok(Vec::new());
    };
    let filters = model.query_filters();
    if !filters.has_filters::<E>() {
        return Ok(Vec::new());
    }
    filters.evaluate::<E>(&context.inner.filter_values.snapshot())
}

/// `select` with the global query filters for `E` added.
fn filtered_select<E: Entity>(
    context: &DbContext,
    select: &SelectStatement,
    apply: bool,
) -> Result<SelectStatement> {
    let mut select = select.clone();
    for filter in global_filters::<E>(context, apply)? {
        select.and_where(filter);
    }
    Ok(select)
}

/// Filtered `select` for a stream, plus the error the stream yields instead of running.
fn prepare_stream<E: Entity>(
    context: &DbContext,
    select: &SelectStatement,
    apply: bool,
    validation_error: Option<String>,
) -> (SelectStatement, Option<DataError>) {
    match filtered_select::<E>(context, select, apply) {
        Ok(select) => (select, validation_error.map(DataError::InvalidEntity)),
        Err(err) => (
            select.clone(),
            Some(validation_error.map_or(err, DataError::InvalidEntity)),
        ),
    }
}

/// Yields a recorded validation error once instead of running the query.
struct ValidatedStream<T> {
    error: Option<DataError>,
    inner: Option<RowStream<T>>,
}

impl<T> ValidatedStream<T> {
    fn new(error: Option<DataError>, inner: RowStream<T>) -> Self {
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
            return Poll::Ready(Some(Err(error)));
        }
        match this.inner.as_mut() {
            Some(inner) => Pin::new(inner).poll_next(cx),
            None => Poll::Ready(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::backend::DbRow;

    use super::*;
    use crate::backend::DbBackend;

    #[derive(Clone)]
    struct Item {
        id: i64,
        name: String,
    }

    impl Entity for Item {
        type Key = i64;
        const TABLE_NAME: &'static str = "items";
        const KEY_COLUMN: &'static str = "id";

        fn key(&self) -> i64 {
            self.id
        }

        fn key_value(key: &i64) -> sea_query::Value {
            (*key).into()
        }

        fn columns() -> &'static [&'static str] {
            &["id", "name"]
        }

        fn to_values(&self) -> Vec<sea_query::Value> {
            vec![self.id.into(), self.name.clone().into()]
        }

        fn from_row(_row: &DbRow) -> Result<Self> {
            unreachable!("not decoded in these tests")
        }
    }

    #[test]
    fn upsert_renders_per_backend() {
        let items = [
            Item {
                id: 1,
                name: "a".to_string(),
            },
            Item {
                id: 2,
                name: "b".to_string(),
            },
        ];
        let stmt = upsert_statement(&items, DbBackend::Sqlite).unwrap();
        assert_eq!(
            DbBackend::Sqlite.build_insert(&stmt).0,
            r#"INSERT INTO "items" ("id", "name") VALUES (?, ?), (?, ?) ON CONFLICT ("id") DO UPDATE SET "name" = "excluded"."name""#
        );
        assert_eq!(
            DbBackend::Postgres.build_insert(&stmt).0,
            r#"INSERT INTO "items" ("id", "name") VALUES ($1, $2), ($3, $4) ON CONFLICT ("id") DO UPDATE SET "name" = "excluded"."name""#
        );
        assert_eq!(
            DbBackend::Mysql.build_insert(&stmt).0,
            "INSERT INTO `items` (`id`, `name`) VALUES (?, ?), (?, ?) ON DUPLICATE KEY UPDATE `name` = VALUES(`name`)"
        );
    }
}

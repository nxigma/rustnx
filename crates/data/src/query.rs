use std::cell::Cell;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use sea_query::{
    Expr, LockBehavior, LockType, OnConflict, Order, Query, SelectStatement, SimpleExpr,
};

use crate::column::{Column, ColumnExpr};
use crate::context::{DbContext, RowStream, fetch_all_bound, fetch_optional_bound, stream_bound};
use crate::entity::{Entity, col};
use crate::error::{DataError, Result};
use crate::include::{IncludeLoader, LoadOptions, NavigationInclude};
use crate::interceptor::CommandKind;
use crate::model::Navigation;
use crate::navigation::{ExprNode, OrderKey, Scope};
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
            clauses: Clauses::default(),
            unsupported_for_bulk: None,
            apply_query_filters: true,
            includes: Vec::new(),
            lock: None,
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

    pub(crate) fn context_ref(&self) -> &DbContext {
        &self.context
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

    /// Starts an upsert whose conflict target is `columns` (a natural key) instead of the
    /// primary key, reporting how many rows were inserted and how many already existed:
    ///
    /// ```ignore
    /// let outcome = db.prices()
    ///     .upsert_on((Price::INSTRUMENT_ID, Price::DAY))
    ///     .update((Price::CLOSE, Price::VOLUME)) // optional; default: every column outside
    ///                                            // the conflict target and the primary key
    ///     .execute(&price)
    ///     .await?;
    /// println!("{} new, {} updated", outcome.inserted, outcome.updated);
    /// ```
    ///
    /// When the context has a model that contains `E`, `columns` must be its primary key or
    /// one of its unique indexes (`has_unique_index`); anything else fails with
    /// [`DataError::InvalidEntity`] before a statement runs.
    ///
    /// The counts come from `RETURNING (xmax = 0)` on PostgreSQL. SQLite and MySQL cannot
    /// report them from the statement itself, so the existing keys are read first in the same
    /// transaction (`FOR UPDATE` on MySQL); a transaction is opened for the call when none is
    /// active. MySQL has no conflict target: `ON DUPLICATE KEY UPDATE` reacts to any unique
    /// key, so a row matching another unique index is updated but counted as inserted.
    pub fn upsert_on<C: crate::model_builder::ColumnList<E>>(&self, columns: C) -> UpsertOn<'_, E> {
        UpsertOn {
            set: self,
            conflict: columns.column_names(),
            update: None,
        }
    }

    /// Inserts `entity` unless it collides with an existing row's key or unique index
    /// (`ON CONFLICT DO NOTHING` on SQLite and PostgreSQL, `INSERT IGNORE` on MySQL).
    /// Returns the number of rows inserted.
    ///
    /// Runs immediately, inside the active transaction if one is open, and does not touch
    /// the change tracker. On MySQL, `INSERT IGNORE` also turns other row errors (such as a
    /// value too long for its column) into warnings.
    pub async fn insert_ignore(&self, entity: &E) -> Result<u64> {
        self.insert_ignore_many(std::slice::from_ref(entity)).await
    }

    /// Inserts several entities in one statement, skipping those that collide with existing
    /// rows; see [`DbSet::insert_ignore`].
    pub async fn insert_ignore_many(&self, entities: &[E]) -> Result<u64> {
        if entities.is_empty() {
            return Ok(0);
        }
        let backend = self.context.inner.pool.backend();
        let (sql, values) = insert_ignore_sql(entities, backend)?;
        self.context
            .execute_bound(&sql, values, E::TABLE_NAME, CommandKind::Insert)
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
    let update_columns: Vec<&'static str> = E::columns()
        .iter()
        .copied()
        .filter(|column| !key_columns.contains(column))
        .collect();
    upsert_statement_on(entities, backend, &key_columns, &update_columns)
}

fn upsert_statement_on<E: Entity>(
    entities: &[E],
    backend: crate::backend::DbBackend,
    conflict_columns: &[&'static str],
    update_columns: &[&'static str],
) -> Result<sea_query::InsertStatement> {
    let update_columns: Vec<_> = update_columns.iter().map(|column| col(column)).collect();
    let mut on_conflict = OnConflict::columns(conflict_columns.iter().map(|column| col(column)));
    if update_columns.is_empty() {
        if backend == crate::backend::DbBackend::Mysql {
            if let Some(first_key) = conflict_columns.first() {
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

/// How many rows an [`UpsertOn`] inserted and how many already existed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct UpsertOutcome {
    /// Rows that did not exist and were inserted.
    pub inserted: u64,
    /// Rows whose conflict target matched an existing row, which was updated (or left as it
    /// was when there is nothing to update).
    pub updated: u64,
}

impl UpsertOutcome {
    /// `inserted + updated`: the number of entities passed in.
    pub fn total(&self) -> u64 {
        self.inserted + self.updated
    }
}

/// An upsert on a natural key, started with [`DbSet::upsert_on`].
#[must_use = "an upsert does nothing until `execute` or `execute_many` is awaited"]
pub struct UpsertOn<'a, E: Entity> {
    set: &'a DbSet<E>,
    conflict: Vec<&'static str>,
    update: Option<Vec<&'static str>>,
}

/// Rows per statement, so a large batch stays below the backends' parameter limits.
const UPSERT_CHUNK_PARAMETERS: usize = 30_000;

impl<'a, E: Entity> UpsertOn<'a, E> {
    /// Columns to overwrite when the row exists. Default: every column outside the conflict
    /// target and the primary key. An empty tuple is not accepted; to keep existing rows
    /// unchanged, use [`DbSet::insert_ignore`].
    pub fn update<C: crate::model_builder::ColumnList<E>>(mut self, columns: C) -> Self {
        self.update = Some(columns.column_names());
        self
    }

    /// Upserts one entity.
    pub async fn execute(self, entity: &E) -> Result<UpsertOutcome> {
        self.execute_many(std::slice::from_ref(entity)).await
    }

    /// Upserts several entities, in statements of at most a few thousand rows.
    pub async fn execute_many(self, entities: &[E]) -> Result<UpsertOutcome> {
        let update = self.validate()?;
        if entities.is_empty() {
            return Ok(UpsertOutcome::default());
        }
        let context = &self.set.context;
        let backend = context.inner.pool.backend();
        let chunk = (UPSERT_CHUNK_PARAMETERS / E::columns().len().max(1)).max(1);
        let mut outcome = UpsertOutcome::default();

        if backend == crate::backend::DbBackend::Postgres {
            for entities in entities.chunks(chunk) {
                let stmt = upsert_statement_on(entities, backend, &self.conflict, &update)?;
                let (sql, values) = backend.build_insert(&stmt);
                let sql = format!("{sql} RETURNING (xmax = 0)");
                let rows = context
                    .fetch_command(&sql, values, E::TABLE_NAME, CommandKind::Upsert)
                    .await?;
                let mut inserted = 0;
                for row in &rows {
                    if row.get_at::<bool>(0)? {
                        inserted += 1;
                    }
                }
                outcome.inserted += inserted;
                outcome.updated += entities.len() as u64 - inserted;
            }
            return Ok(outcome);
        }

        // SQLite and MySQL: read the existing keys, then upsert, in one transaction.
        let transaction = if context.in_transaction().await {
            None
        } else {
            Some(context.begin_transaction().await?)
        };
        for entities in entities.chunks(chunk) {
            let inserted = self.count_new_keys(entities, backend).await?;
            let stmt = upsert_statement_on(entities, backend, &self.conflict, &update)?;
            let (sql, values) = backend.build_insert(&stmt);
            context
                .execute_bound(&sql, values, E::TABLE_NAME, CommandKind::Upsert)
                .await?;
            outcome.inserted += inserted;
            outcome.updated += entities.len() as u64 - inserted;
        }
        if let Some(transaction) = transaction {
            transaction.commit().await?;
        }
        Ok(outcome)
    }

    /// Checks the conflict target and returns the columns to update.
    fn validate(&self) -> Result<Vec<&'static str>> {
        let invalid = |message: String| DataError::InvalidEntity(message);
        let table = E::TABLE_NAME;
        if self.conflict.is_empty() {
            return Err(invalid(format!(
                "upsert_on on '{table}' needs at least one column"
            )));
        }
        let columns = E::columns();
        let mut sorted = self.conflict.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() != self.conflict.len() {
            return Err(invalid(format!(
                "upsert_on on '{table}' lists a column twice: {:?}",
                self.conflict
            )));
        }
        let key = E::key_columns();
        let same_set = |other: &[&'static str]| {
            let mut other = other.to_vec();
            other.sort_unstable();
            other == sorted
        };
        if let Some(metadata) = self
            .set
            .context
            .model()
            .and_then(|model| model.entity(table))
        {
            let unique = same_set(&key)
                || metadata
                    .indexes
                    .iter()
                    .any(|index| index.unique && same_set(&index.columns));
            if !unique {
                return Err(invalid(format!(
                    "upsert_on on '{table}': {:?} is neither the primary key nor a unique index; \
                     declare it with has_unique_index",
                    self.conflict
                )));
            }
        }
        let update = match &self.update {
            Some(update) => {
                if update.is_empty() {
                    return Err(invalid(format!(
                        "upsert_on on '{table}': update() needs at least one column; use insert_ignore to keep existing rows"
                    )));
                }
                if let Some(column) = update.iter().find(|column| self.conflict.contains(column)) {
                    return Err(invalid(format!(
                        "upsert_on on '{table}': column '{column}' is in the conflict target and cannot be updated"
                    )));
                }
                update.clone()
            }
            None => columns
                .iter()
                .copied()
                .filter(|column| !self.conflict.contains(column) && !key.contains(column))
                .collect(),
        };
        Ok(update)
    }

    /// Rows of `entities` whose conflict key is not in the table yet. Keys with a NULL never
    /// conflict, so those rows are always new.
    async fn count_new_keys(
        &self,
        entities: &[E],
        backend: crate::backend::DbBackend,
    ) -> Result<u64> {
        let positions: Vec<usize> = self
            .conflict
            .iter()
            .map(|column| {
                E::columns()
                    .iter()
                    .position(|candidate| candidate == column)
                    .ok_or_else(|| {
                        DataError::InvalidEntity(format!(
                            "upsert_on: '{column}' is not a column of '{}'",
                            E::TABLE_NAME
                        ))
                    })
            })
            .collect::<Result<_>>()?;
        let mut null_keys = 0u64;
        let mut keys: Vec<Vec<sea_query::Value>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entity in entities {
            let values = entity.to_values();
            let key: Vec<sea_query::Value> = positions
                .iter()
                .map(|index| values[*index].clone())
                .collect();
            if key.iter().any(is_null_value) {
                null_keys += 1;
            } else if seen.insert(format!("{key:?}")) {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return Ok(null_keys);
        }
        let mut any = sea_query::Cond::any();
        for key in &keys {
            let mut all = sea_query::Cond::all();
            for (column, value) in self.conflict.iter().zip(key) {
                all = all.add(Expr::col(col(column)).eq(value.clone()));
            }
            any = any.add(all);
        }
        let mut select = Query::select();
        select
            .columns(self.conflict.iter().map(|column| col(column)))
            .from(col(E::TABLE_NAME))
            .cond_where(any);
        if backend == crate::backend::DbBackend::Mysql {
            // Locks the existing rows and the gaps of missing keys until the upsert ran.
            select.lock(LockType::Update);
        }
        let (sql, values) = backend.build_select(&select);
        let context = &self.set.context;
        let existing = fetch_all_bound(&context.inner.pool, &context.inner.active_tx, &sql, values)
            .await?
            .len() as u64;
        Ok(keys.len() as u64 - existing.min(keys.len() as u64) + null_keys)
    }
}

fn is_null_value(value: &sea_query::Value) -> bool {
    *value == value.as_null()
}

fn insert_ignore_sql<E: Entity>(
    entities: &[E],
    backend: crate::backend::DbBackend,
) -> Result<(String, sea_query::Values)> {
    let mut stmt = Query::insert();
    stmt.into_table(col(E::TABLE_NAME))
        .columns(E::columns().iter().map(|column| col(column)));
    for entity in entities {
        stmt.values(entity.to_values().into_iter().map(SimpleExpr::from))
            .map_err(|err| DataError::InvalidEntity(err.to_string()))?;
    }
    if backend == crate::backend::DbBackend::Mysql {
        let (sql, values) = backend.build_insert(&stmt);
        let sql = sql
            .strip_prefix("INSERT ")
            .map(|rest| format!("INSERT IGNORE {rest}"))
            .ok_or_else(|| DataError::InvalidEntity(format!("unexpected INSERT: {sql}")))?;
        return Ok((sql, values));
    }
    stmt.on_conflict(OnConflict::new().do_nothing().to_owned());
    Ok(backend.build_insert(&stmt))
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
    /// `WHERE`, `HAVING`, and `ORDER BY`, resolved when the query runs.
    clauses: Clauses,
    /// The first clause set-based operations cannot honor (`skip`, `take`, `group_by`, ...).
    unsupported_for_bulk: Option<&'static str>,
    /// Whether the model's global query filters apply (see `ignore_query_filters`).
    apply_query_filters: bool,
    /// Navigations loaded after the query runs (`include` / `include_with`).
    includes: Vec<Arc<dyn IncludeLoader<E>>>,
    lock: Option<RowLock>,
    _marker: PhantomData<fn() -> E>,
}

/// A row lock requested with `for_update` / `for_share`.
#[derive(Debug, Clone, Copy)]
struct RowLock {
    kind: Option<LockType>,
    behavior: Option<LockBehavior>,
}

fn apply_lock(
    select: &mut SelectStatement,
    lock: Option<RowLock>,
    backend: crate::backend::DbBackend,
) -> Result<()> {
    let Some(lock) = lock else {
        return Ok(());
    };
    let Some(kind) = lock.kind else {
        return Err(DataError::InvalidEntity(
            "skip_locked() / no_wait() need for_update() or for_share()".to_string(),
        ));
    };
    if backend == crate::backend::DbBackend::Sqlite {
        return Err(DataError::InvalidEntity(
            "SQLite has no row locks; for_update() / for_share() need PostgreSQL or MySQL \
             (SQLite transactions lock the whole database)"
                .to_string(),
        ));
    }
    match lock.behavior {
        Some(behavior) => select.lock_with_behavior(kind, behavior),
        None => select.lock(kind),
    };
    Ok(())
}

impl<E: Entity> Clone for DbQuery<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            select: self.select.clone(),
            tracking: self.tracking,
            validation_error: self.validation_error.clone(),
            clauses: self.clauses.clone(),
            unsupported_for_bulk: self.unsupported_for_bulk,
            apply_query_filters: self.apply_query_filters,
            includes: self.includes.clone(),
            lock: self.lock,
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

/// Clauses that may use navigations, so they are resolved against the model when the
/// query runs (in call order, which keeps `ORDER BY` stable).
#[derive(Clone, Default)]
struct Clauses {
    filters: Vec<ExprNode>,
    havings: Vec<ExprNode>,
    orders: Vec<(ExprNode, Order)>,
    /// `DISTINCT ON` columns (PostgreSQL).
    distinct_on: Vec<&'static str>,
}

fn push_order<E: Entity>(
    clauses: &mut Clauses,
    validation_error: &mut Option<String>,
    key: impl OrderKey<E>,
    order: Order,
) {
    match key.order_node() {
        Ok(node) => clauses.orders.push((node, order)),
        Err(message) => {
            validation_error.get_or_insert(message);
        }
    }
}

fn push_try_order<E: Entity>(clauses: &mut Clauses, column: &str, order: Order) -> Result<()> {
    validate_mapped_column::<E>(column)?;
    clauses
        .orders
        .push((ExprNode::ready(Expr::col(col(column))), order));
    Ok(())
}

impl<E: Entity> DbQuery<E> {
    /// Adds a typed `WHERE` predicate (combined with `AND`).
    pub fn filter(mut self, expr: impl Into<ColumnExpr<E>>) -> Self {
        self.clauses.filters.push(expr.into().into_node());
        self
    }

    /// Adds an ascending `ORDER BY` key: a column, an aggregate, or a navigation value.
    pub fn order_by(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Asc,
        );
        self
    }

    /// Adds a descending `ORDER BY` key.
    pub fn order_by_desc(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Desc,
        );
        self
    }

    /// Adds a subsequent ascending `ORDER BY` key.
    pub fn then_by(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Asc,
        );
        self
    }

    /// Adds a subsequent descending `ORDER BY` key.
    pub fn then_by_desc(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Desc,
        );
        self
    }

    /// Adds a validated raw `ORDER BY` clause for a mapped column name.
    pub fn try_order_by(mut self, column: &str, order: Order) -> Result<Self> {
        push_try_order::<E>(&mut self.clauses, column, order)?;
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
        self.clauses.havings.push(expr.into().into_node());
        self
    }

    /// Projects the query through typed columns and aggregate expressions.
    pub fn select(self, selection: impl SelectExpression<E>) -> DbSelectQuery<E> {
        DbSelectQuery {
            context: self.context,
            select: self.select,
            clauses: self.clauses,
            projection: selection.selection_nodes(),
            lock: self.lock,
            tracking: self.tracking,
            validation_error: self.validation_error,
            apply_query_filters: self.apply_query_filters,
            _marker: PhantomData,
        }
    }

    /// Skips the model's global query filters for this query (EF Core
    /// `IgnoreQueryFilters`), for example to list soft-deleted rows.
    ///
    /// Applies to included navigations too.
    pub fn ignore_query_filters(mut self) -> Self {
        self.apply_query_filters = false;
        self
    }

    /// Loads a navigation of every result (EF Core `Include` with `AsSplitQuery`).
    ///
    /// After the query runs, the related entities are loaded with one
    /// `WHERE <join column> IN (...)` query per 1,000 distinct join values and stored in
    /// the navigation field. The relation must be configured in the context's model
    /// (`has_one` / `has_many` with a foreign key).
    ///
    /// ```ignore
    /// let orders = db.orders.query().include(Order::CUSTOMER).include(Order::ITEMS).to_list().await?;
    /// ```
    ///
    /// Included entities follow the query: they are tracked when it is tracked, and the
    /// target's global query filters apply unless the query calls `ignore_query_filters()`.
    /// Applies to `to_list` and `first_or_default`; `stream()` with includes fails.
    pub fn include<T: Entity>(self, navigation: Navigation<E, T>) -> Self {
        self.include_with(navigation, |query| query)
    }

    /// Loads a navigation through a query you shape (EF Core filtered `Include` and
    /// `ThenInclude`): `configure` receives the navigation's `DbQuery<T>` and can add
    /// `filter`, ordering, and further includes.
    ///
    /// ```ignore
    /// db.orders.query()
    ///     .include_with(Order::ITEMS, |items| {
    ///         items.filter(OrderItem::QUANTITY.gt(0))
    ///             .order_by(OrderItem::LINE_NO)
    ///             .include(OrderItem::PRODUCT)
    ///     })
    ///     .to_list()
    ///     .await?;
    /// ```
    ///
    /// `skip`, `take`, `group_by`, and `having` are rejected inside `configure`: they would
    /// apply to all parents together, not per parent.
    pub fn include_with<T: Entity>(
        mut self,
        navigation: Navigation<E, T>,
        configure: impl FnOnce(DbQuery<T>) -> DbQuery<T>,
    ) -> Self {
        let query = configure(DbSet::<T>::new(self.context.clone(), self.tracking).query());
        if self.validation_error.is_none() {
            if let Some(error) = &query.validation_error {
                self.validation_error = Some(error.clone());
            } else if let Some(clause) = query.unsupported_for_bulk {
                self.validation_error = Some(format!(
                    "include_with('{}') supports filter, ordering, and include only; remove {clause}()",
                    navigation.name()
                ));
            }
        }
        self.includes
            .push(Arc::new(NavigationInclude { navigation, query }));
        self
    }

    pub(crate) fn set_tracking(&mut self, tracking: bool) {
        self.tracking = tracking;
    }

    pub(crate) async fn load_includes(&self, results: &mut [E]) -> Result<()> {
        let options = LoadOptions {
            tracking: self.tracking,
            apply_query_filters: self.apply_query_filters,
        };
        for include in &self.includes {
            include.load(&self.context, results, options).await?;
        }
        Ok(())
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

    /// Keeps the first row of each group of rows with equal `columns` (PostgreSQL
    /// `SELECT DISTINCT ON`), for "latest row per key" queries:
    ///
    /// ```ignore
    /// // The latest price of every instrument.
    /// let latest = db.prices.query()
    ///     .distinct_on(Price::INSTRUMENT_ID)
    ///     .order_by_desc(Price::DAY)
    ///     .to_list()
    ///     .await?;
    /// ```
    ///
    /// The `ORDER BY` then picks the first row of each group. PostgreSQL requires it to
    /// start with the `DISTINCT ON` columns, so those not already leading it are added in
    /// front, ascending. Other backends fail with [`DataError::UnsupportedBackend`]; write
    /// the query with a window function in raw SQL there. Cannot be combined with `count`,
    /// `any`, or set-based updates and deletes.
    pub fn distinct_on<C: crate::model_builder::ColumnList<E>>(mut self, columns: C) -> Self {
        self.unsupported_for_bulk.get_or_insert("distinct_on");
        for name in columns.column_names() {
            if !E::columns().contains(&name) {
                self.validation_error.get_or_insert(format!(
                    "distinct_on: column '{name}' is not mapped on entity table '{}'",
                    E::TABLE_NAME
                ));
            } else if !self.clauses.distinct_on.contains(&name) {
                self.clauses.distinct_on.push(name);
            }
        }
        self
    }

    /// Locks the selected rows until the transaction ends (`FOR UPDATE`).
    ///
    /// Use it inside [`DbContext::begin_transaction`](struct@crate::DbContext): outside one,
    /// the lock is released as soon as the statement finishes. Only the root rows are
    /// locked, so it cannot be combined with `include`. SQLite has no row locks and fails
    /// the query.
    ///
    /// ```ignore
    /// let tx = db.core().begin_transaction().await?;
    /// let job = db.jobs.query()
    ///     .filter(Job::STATUS.eq("queued"))
    ///     .order_by(Job::ID)
    ///     .for_update()
    ///     .skip_locked()
    ///     .first_or_default()
    ///     .await?;
    /// ```
    pub fn for_update(mut self) -> Self {
        self.lock_kind(LockType::Update);
        self
    }

    /// Takes a shared lock on the selected rows until the transaction ends (`FOR SHARE`):
    /// other transactions can read them but not change them. See [`DbQuery::for_update`].
    pub fn for_share(mut self) -> Self {
        self.lock_kind(LockType::Share);
        self
    }

    /// Skips rows another transaction has locked instead of waiting (`SKIP LOCKED`), for
    /// work queues. Needs `for_update` or `for_share`.
    pub fn skip_locked(mut self) -> Self {
        self.lock_behavior(LockBehavior::SkipLocked);
        self
    }

    /// Fails at once when a row is locked by another transaction (`NOWAIT`) instead of
    /// waiting. Needs `for_update` or `for_share`.
    pub fn no_wait(mut self) -> Self {
        self.lock_behavior(LockBehavior::Nowait);
        self
    }

    fn lock_kind(&mut self, kind: LockType) {
        self.unsupported_for_bulk.get_or_insert("for_update");
        self.lock
            .get_or_insert(RowLock {
                kind: None,
                behavior: None,
            })
            .kind = Some(kind);
    }

    fn lock_behavior(&mut self, behavior: LockBehavior) {
        self.lock
            .get_or_insert(RowLock {
                kind: None,
                behavior: None,
            })
            .behavior = Some(behavior);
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
        let select = self.build_statement()?;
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
        self.load_includes(&mut results).await?;

        Ok(results)
    }

    /// Executes the query and returns the first matching entity, if any.
    pub async fn first_or_default(mut self) -> Result<Option<E>> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        self.select.limit(1);
        let select = self.build_statement()?;
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
        let Some(row) = fetch_optional_bound(
            &self.context.inner.pool,
            &self.context.inner.active_tx,
            &sql,
            values,
        )
        .await?
        else {
            // Still validate the includes, so misconfiguration does not depend on the data.
            self.load_includes(&mut []).await?;
            return Ok(None);
        };
        let mut entity = E::from_row(&row)?;
        if self.tracking {
            self.context
                .inner
                .tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .attach_unchanged(&entity);
        }
        self.load_includes(std::slice::from_mut(&mut entity))
            .await?;
        Ok(Some(entity))
    }

    /// Executes a `COUNT(*)` query for the current filter.
    pub async fn count(self) -> Result<i64> {
        if let Some(err) = self.validation_error {
            return Err(DataError::InvalidEntity(err));
        }
        let count = [ExprNode::ready(Expr::col(sea_query::Asterisk).count())];
        let select = build_select::<E>(
            &self.context,
            &self.select,
            &self.clauses,
            Some(&count),
            self.apply_query_filters,
            false,
        )?;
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
    pub fn stream(mut self) -> impl Stream<Item = Result<E>> + Send + 'static {
        let built = self.build_statement();
        let validation_error = if self.includes.is_empty() {
            self.validation_error.take()
        } else {
            self.validation_error.take().or_else(|| {
                Some(
                    "stream() does not load includes; use to_list() or first_or_default()"
                        .to_string(),
                )
            })
        };
        let (select, error) = prepare_stream(built, &self.select, validation_error);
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
        let filters = self.resolved_filters()?;
        let mut stmt = Query::delete();
        stmt.from_table(col(E::TABLE_NAME));
        for filter in filters {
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
        let filters = self.resolved_filters()?;
        let mut stmt = Query::update();
        stmt.table(col(E::TABLE_NAME));
        for (column, value) in builder.assignments {
            stmt.value(col(column), value);
        }
        for filter in filters {
            stmt.and_where(filter);
        }
        let (sql, values) = self.context.inner.pool.backend().build_update(&stmt);
        self.context
            .execute_bound(&sql, values, E::TABLE_NAME, CommandKind::ExecuteUpdate)
            .await
    }

    fn build_statement(&self) -> Result<SelectStatement> {
        if self.lock.is_some() && !self.includes.is_empty() {
            return Err(DataError::InvalidEntity(
                "for_update() / for_share() cannot be combined with include(): included rows \
                 are loaded by separate queries and would not be locked"
                    .to_string(),
            ));
        }
        let mut select = build_select::<E>(
            &self.context,
            &self.select,
            &self.clauses,
            None,
            self.apply_query_filters,
            true,
        )?;
        apply_lock(&mut select, self.lock, self.context.inner.pool.backend())?;
        Ok(select)
    }

    /// The `WHERE` predicates and global filters, for `execute_update` / `execute_delete`.
    fn resolved_filters(&self) -> Result<Vec<SimpleExpr>> {
        let values = self.context.inner.filter_values.snapshot();
        let aliases = Cell::new(0);
        let scope = Scope::root(
            self.context.inner.pool.backend(),
            self.context.model(),
            &values,
            self.apply_query_filters,
            &aliases,
        );
        let mut filters = self
            .clauses
            .filters
            .iter()
            .map(|filter| filter.resolve(&scope))
            .collect::<Result<Vec<_>>>()?;
        filters.extend(scope.global_filters::<E>()?);
        Ok(filters)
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
        let select = self.build_statement()?;
        Ok(self.context.inner.pool.backend().build_select(&select).0)
    }
}

/// Query builder for [`Projection`] outputs such as tuples and `#[derive(FromRow)]` DTOs.
pub struct DbSelectQuery<E: Entity> {
    context: DbContext,
    select: SelectStatement,
    clauses: Clauses,
    projection: Vec<ExprNode>,
    lock: Option<RowLock>,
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
            clauses: self.clauses.clone(),
            projection: self.projection.clone(),
            lock: self.lock,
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
        self.clauses.filters.push(expr.into().into_node());
        self
    }

    /// Adds an ascending `ORDER BY` key: a column, an aggregate, or a navigation value.
    pub fn order_by(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Asc,
        );
        self
    }

    /// Adds a descending `ORDER BY` key.
    pub fn order_by_desc(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Desc,
        );
        self
    }

    /// Adds a subsequent ascending `ORDER BY` key.
    pub fn then_by(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
            Order::Asc,
        );
        self
    }

    /// Adds a subsequent descending `ORDER BY` key.
    pub fn then_by_desc(mut self, key: impl OrderKey<E>) -> Self {
        push_order(
            &mut self.clauses,
            &mut self.validation_error,
            key,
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
        self.clauses.havings.push(expr.into().into_node());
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
        let select = self.build_statement()?;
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
        let select = self.build_statement()?;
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
        let (select, error) =
            prepare_stream(self.build_statement(), &self.select, self.validation_error);
        let (sql, values) = self.context.inner.pool.backend().build_select(&select);
        let stream = stream_bound(self.context, sql, values, |row| {
            P::from_projected_row(row, 0)
        });
        ValidatedStream::new(error, stream)
    }

    fn build_statement(&self) -> Result<SelectStatement> {
        let mut select = build_select::<E>(
            &self.context,
            &self.select,
            &self.clauses,
            Some(&self.projection),
            self.apply_query_filters,
            true,
        )?;
        apply_lock(&mut select, self.lock, self.context.inner.pool.backend())?;
        Ok(select)
    }

    /// Returns the SQL this projection sends to the database, with placeholders for bound
    /// values.
    ///
    /// Includes the model's global query filters; fails when a filter cannot be evaluated
    /// (for example a missing filter value).
    pub fn to_query_string(&self) -> Result<String> {
        let select = self.build_statement()?;
        Ok(self.context.inner.pool.backend().build_select(&select).0)
    }
}

/// `base` with the clauses, the projection, and the global query filters for `E`
/// resolved against the context's model and filter values.
fn build_select<E: Entity>(
    context: &DbContext,
    base: &SelectStatement,
    clauses: &Clauses,
    projection: Option<&[ExprNode]>,
    apply_query_filters: bool,
    orders: bool,
) -> Result<SelectStatement> {
    let values = context.inner.filter_values.snapshot();
    let aliases = Cell::new(0);
    let scope = Scope::root(
        context.inner.pool.backend(),
        context.model(),
        &values,
        apply_query_filters,
        &aliases,
    );
    let mut select = base.clone();
    if let Some(projection) = projection {
        select.clear_selects();
        for node in projection {
            select.expr(node.resolve(&scope)?);
        }
    }
    for filter in &clauses.filters {
        select.and_where(filter.resolve(&scope)?);
    }
    for filter in scope.global_filters::<E>()? {
        select.and_where(filter);
    }
    for having in &clauses.havings {
        select.and_having(having.resolve(&scope)?);
    }
    let mut resolved_orders = Vec::new();
    if orders {
        for (node, order) in &clauses.orders {
            resolved_orders.push((node.resolve(&scope)?, order.clone()));
        }
    }
    if !clauses.distinct_on.is_empty() {
        let backend = context.inner.pool.backend();
        if backend != crate::backend::DbBackend::Postgres {
            return Err(DataError::UnsupportedBackend {
                backend,
                feature: "distinct_on",
            });
        }
        if !orders {
            return Err(DataError::InvalidEntity(
                "distinct_on() cannot be combined with count() or any(); load the rows with to_list()"
                    .to_string(),
            ));
        }
        let distinct: Vec<SimpleExpr> = clauses
            .distinct_on
            .iter()
            .map(|name| SimpleExpr::from(Expr::col(col(name))))
            .collect();
        // Distinct columns already leading the ORDER BY keep their direction; the rest go
        // in front, ascending.
        let leading = resolved_orders
            .iter()
            .take_while(|(expr, _)| distinct.contains(expr))
            .count();
        let missing: Vec<(SimpleExpr, Order)> = distinct
            .iter()
            .filter(|expr| !resolved_orders[..leading].iter().any(|(e, _)| e == *expr))
            .map(|expr| (expr.clone(), Order::Asc))
            .collect();
        resolved_orders.splice(0..0, missing);
        select.distinct_on(clauses.distinct_on.iter().map(|name| col(name)));
    }
    for (expr, order) in resolved_orders {
        select.order_by_expr(expr, order);
    }
    Ok(select)
}

/// The built `select` for a stream, plus the error the stream yields instead of running.
fn prepare_stream(
    built: Result<SelectStatement>,
    base: &SelectStatement,
    validation_error: Option<String>,
) -> (SelectStatement, Option<DataError>) {
    match built {
        Ok(select) => (select, validation_error.map(DataError::InvalidEntity)),
        Err(err) => (
            base.clone(),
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

// These tests render SQL for every backend, so they need all three.
#[cfg(all(test, feature = "sqlite", feature = "postgres", feature = "mysql"))]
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
    fn insert_ignore_renders_per_backend() {
        let items = [Item {
            id: 1,
            name: "a".to_string(),
        }];
        assert_eq!(
            insert_ignore_sql(&items, DbBackend::Sqlite).unwrap().0,
            r#"INSERT INTO "items" ("id", "name") VALUES (?, ?) ON CONFLICT  DO NOTHING"#
        );
        assert_eq!(
            insert_ignore_sql(&items, DbBackend::Postgres).unwrap().0,
            r#"INSERT INTO "items" ("id", "name") VALUES ($1, $2) ON CONFLICT  DO NOTHING"#
        );
        assert_eq!(
            insert_ignore_sql(&items, DbBackend::Mysql).unwrap().0,
            "INSERT IGNORE INTO `items` (`id`, `name`) VALUES (?, ?)"
        );
    }

    #[test]
    fn locks_render_per_backend() {
        let lock = |kind, behavior| {
            let mut select = Query::select();
            select.column(col("id")).from(col("items"));
            apply_lock(
                &mut select,
                Some(RowLock { kind, behavior }),
                DbBackend::Postgres,
            )
            .map(|()| select)
        };
        let update = lock(Some(LockType::Update), Some(LockBehavior::SkipLocked)).unwrap();
        assert_eq!(
            DbBackend::Postgres.build_select(&update).0,
            r#"SELECT "id" FROM "items" FOR UPDATE SKIP LOCKED"#
        );
        assert_eq!(
            DbBackend::Mysql.build_select(&update).0,
            "SELECT `id` FROM `items` FOR UPDATE SKIP LOCKED"
        );
        let share = lock(Some(LockType::Share), Some(LockBehavior::Nowait)).unwrap();
        assert_eq!(
            DbBackend::Mysql.build_select(&share).0,
            "SELECT `id` FROM `items` FOR SHARE NOWAIT"
        );
        assert!(lock(None, Some(LockBehavior::Nowait)).is_err());

        let mut select = Query::select();
        let sqlite = apply_lock(
            &mut select,
            Some(RowLock {
                kind: Some(LockType::Update),
                behavior: None,
            }),
            DbBackend::Sqlite,
        );
        assert!(
            matches!(sqlite, Err(DataError::InvalidEntity(m)) if m.contains("SQLite has no row locks"))
        );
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

use std::marker::PhantomData;
use std::sync::Mutex;

use sea_query::{Expr, Order, Query, SelectStatement, SimpleExpr};
use sqlx::Row;

use crate::backend::DbPool;
use crate::context::{SharedActiveTx, fetch_all_bound, fetch_optional_bound};
use crate::entity::{Entity, col};
use crate::error::{DataError, Result};
use crate::tracker::ChangeTracker;

/// Typed set of [`Entity`] records within a [`crate::DbContext`].
pub struct DbSet<'a, E: Entity> {
    pool: &'a DbPool,
    tracker: &'a Mutex<ChangeTracker>,
    active_tx: &'a SharedActiveTx,
    default_tracking: bool,
    _marker: PhantomData<fn() -> E>,
}

impl<'a, E: Entity> DbSet<'a, E> {
    pub(crate) fn new(
        pool: &'a DbPool,
        tracker: &'a Mutex<ChangeTracker>,
        active_tx: &'a SharedActiveTx,
        default_tracking: bool,
    ) -> Self {
        Self {
            pool,
            tracker,
            active_tx,
            default_tracking,
            _marker: PhantomData,
        }
    }

    /// Starts a fluent query over `E`.
    pub fn query(&self) -> DbQuery<'a, E> {
        let mut select = Query::select();
        select
            .columns(E::columns().iter().map(|c| col(c)))
            .from(col(E::TABLE_NAME));

        DbQuery {
            pool: self.pool,
            tracker: self.tracker,
            active_tx: self.active_tx,
            select,
            tracking: self.default_tracking,
            validation_error: None,
            _marker: PhantomData,
        }
    }

    /// Starts a fluent query over `E` with change tracking disabled.
    pub fn as_no_tracking(&self) -> DbQuery<'a, E> {
        self.query().as_no_tracking()
    }

    /// Starts a fluent query over `E` with change tracking enabled.
    pub fn as_tracking(&self) -> DbQuery<'a, E> {
        self.query().as_tracking()
    }

    /// Finds an entity by primary key without attaching it to [`ChangeTracker`].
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
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .add(entity);
    }

    /// Marks an entity as `Modified` in the change tracker.
    pub fn update(&self, entity: &E) {
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .update(entity);
    }

    /// Marks an entity as `Deleted` in the change tracker.
    pub fn remove(&self, entity: &E) {
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(entity);
    }

    /// Marks an entity by primary key as `Deleted` in the change tracker.
    pub fn remove_by_key(&self, key: &E::Key) {
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove_by_key::<E>(key);
    }
}

fn apply_key_filter<'a, E: Entity>(mut query: DbQuery<'a, E>, key: &E::Key) -> DbQuery<'a, E> {
    let columns = E::key_columns();
    let values = E::key_values(key);
    for (column, value) in columns.into_iter().zip(values) {
        query = query.filter(Expr::col(col(column)).eq(value));
    }
    query
}

/// Fluent LINQ-like query builder over a [`DbSet`].
pub struct DbQuery<'a, E: Entity> {
    pool: &'a DbPool,
    tracker: &'a Mutex<ChangeTracker>,
    active_tx: &'a SharedActiveTx,
    select: SelectStatement,
    tracking: bool,
    validation_error: Option<DataError>,
    _marker: PhantomData<fn() -> E>,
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

impl<'a, E: Entity> DbQuery<'a, E> {
    /// Adds a `WHERE` predicate (combined with `AND`).
    pub fn filter(mut self, expr: SimpleExpr) -> Self {
        self.select.and_where(expr);
        self
    }

    /// Adds an `ORDER BY` clause for a mapped entity column (`E::columns()`).
    ///
    /// If `column` is not part of `E::columns()`, query execution returns
    /// [`DataError::InvalidEntity`] instead of querying unmapped columns.
    pub fn order_by(mut self, column: &str, order: Order) -> Self {
        match validate_mapped_column::<E>(column) {
            Ok(()) => {
                self.select.order_by(col(column), order);
            }
            Err(err) => {
                if self.validation_error.is_none() {
                    self.validation_error = Some(err);
                }
            }
        }
        self
    }

    /// Validated `ORDER BY` builder returning [`DataError::InvalidEntity`] immediately if `column`
    /// is not mapped in `E::columns()`.
    pub fn try_order_by(mut self, column: &str, order: Order) -> Result<Self> {
        validate_mapped_column::<E>(column)?;
        self.select.order_by(col(column), order);
        Ok(self)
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

    /// Disables attaching loaded entities to [`ChangeTracker`].
    pub fn as_no_tracking(mut self) -> Self {
        self.tracking = false;
        self
    }

    /// Enables attaching loaded entities to [`ChangeTracker`].
    pub fn as_tracking(mut self) -> Self {
        self.tracking = true;
        self
    }

    /// Executes the query and returns all matching entities.
    pub async fn to_list(self) -> Result<Vec<E>> {
        if let Some(err) = self.validation_error {
            return Err(err);
        }
        let (sql, values) = self.pool.backend().build_select(&self.select);
        let rows = fetch_all_bound(self.pool, self.active_tx, &sql, values).await?;
        let mut results = Vec::with_capacity(rows.len());
        for row in &rows {
            results.push(E::from_row(row)?);
        }

        if self.tracking && !results.is_empty() {
            let mut tracker = self.tracker.lock().unwrap_or_else(|p| p.into_inner());
            for entity in &results {
                tracker.attach_unchanged(entity);
            }
        }

        Ok(results)
    }

    /// Executes the query and returns the first matching entity, if any.
    pub async fn first_or_default(mut self) -> Result<Option<E>> {
        if let Some(err) = self.validation_error {
            return Err(err);
        }
        self.select.limit(1);
        let (sql, values) = self.pool.backend().build_select(&self.select);
        let Some(row) = fetch_optional_bound(self.pool, self.active_tx, &sql, values).await? else {
            return Ok(None);
        };
        let entity = E::from_row(&row)?;
        if self.tracking {
            self.tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .attach_unchanged(&entity);
        }
        Ok(Some(entity))
    }

    /// Executes a `COUNT(*)` query for the current filter.
    pub async fn count(mut self) -> Result<i64> {
        if let Some(err) = self.validation_error {
            return Err(err);
        }
        self.select.clear_selects();
        self.select.clear_order_by();
        self.select.expr(Expr::col(sea_query::Asterisk).count());
        let (sql, values) = self.pool.backend().build_select(&self.select);
        let row = fetch_optional_bound(self.pool, self.active_tx, &sql, values).await?;
        match row {
            Some(r) => Ok(r.try_get::<i64, _>(0)?),
            None => Ok(0),
        }
    }

    /// Returns `true` if at least one matching row exists.
    pub async fn any(self) -> Result<bool> {
        Ok(self.count().await? > 0)
    }
}

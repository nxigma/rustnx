use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rustnx_hosting::{Options, OptionsServiceCollectionExt, ServiceCollection};
use sea_query::Values as SeaValues;
use tokio::sync::Mutex as AsyncMutex;

use crate::backend::{ContextPool, DbContextOptions, DbPool, DbRow, DriverTransaction};
use crate::entity::Entity;
use crate::error::{DataError, Result};
use crate::filters::FilterValues;
use crate::interceptor::{
    self, CommandEvent, CommandKind, Interceptors, SaveChangesEvent, SaveChangesInterceptor,
};
use crate::model_builder::ModelMetadata;
use crate::query::DbSet;
use crate::tracker::{
    ChangeTracker, ChangeTrackerSnapshot, EntityState, PendingStatement, QueryTrackingBehavior,
};

pub(crate) struct ActiveTransaction {
    pub(crate) tx: DriverTransaction,
    pub(crate) savepoint_seq: u64,
    pub(crate) poisoned: Option<String>,
}

pub(crate) type SharedActiveTx = Arc<AsyncMutex<Option<ActiveTransaction>>>;

fn ensure_not_poisoned(active: &ActiveTransaction) -> Result<()> {
    if let Some(reason) = &active.poisoned {
        return Err(DataError::Transaction(format!(
            "active transaction is poisoned and must be rolled back: {reason}"
        )));
    }
    Ok(())
}

async fn rollback_savepoint_or_poison(active: &mut ActiveTransaction, name: &str) {
    if let Err(err) = rollback_savepoint_on(&mut active.tx, name).await {
        tracing::warn!(
            savepoint = %name,
            error = %err,
            "failed to roll back savepoint; poisoning active transaction"
        );
        active
            .poisoned
            .get_or_insert_with(|| format!("failed to roll back savepoint `{name}`: {err}"));
    }
}

fn validate_savepoint_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(DataError::Transaction(
            "savepoint name must not be empty".to_string(),
        ));
    };
    if name.len() > 64 {
        return Err(DataError::Transaction(
            "savepoint name must be at most 64 characters".to_string(),
        ));
    }
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(DataError::Transaction(format!(
            "invalid savepoint name {name:?}: use ASCII letters, digits, and underscores only"
        )));
    }
    Ok(())
}

fn concurrency_conflict_error(state: EntityState, table: &str, key_repr: &str) -> DataError {
    let op = match state {
        EntityState::Modified => "update",
        EntityState::Deleted => "delete",
        EntityState::Added | EntityState::Unchanged => "write",
    };
    DataError::ConcurrencyConflict(format!(
        "{op} on table '{table}' for key {key_repr} affected 0 rows (entity does not exist or was concurrently modified)",
    ))
}

struct UowDropGuard<'a> {
    context: &'a DbContext,
    snapshot: Option<ChangeTrackerSnapshot>,
    savepoint: Option<String>,
    owns_transaction: bool,
    armed: bool,
}

impl<'a> UowDropGuard<'a> {
    fn new(
        context: &'a DbContext,
        snapshot: ChangeTrackerSnapshot,
        savepoint: Option<String>,
        owns_transaction: bool,
    ) -> Self {
        Self {
            context,
            snapshot: Some(snapshot),
            savepoint,
            owns_transaction,
            armed: true,
        }
    }

    fn take_snapshot(&mut self) -> Option<ChangeTrackerSnapshot> {
        self.snapshot.take()
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for UowDropGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(snapshot) = self.snapshot.take() {
            self.context
                .inner
                .tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .restore(snapshot);
        }
        if self.owns_transaction {
            release_active_transaction(&self.context.inner.active_tx);
        } else if let Some(name) = self.savepoint.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let active_tx = Arc::clone(&self.context.inner.active_tx);
                handle.spawn(async move {
                    let mut guard = active_tx.lock().await;
                    if let Some(active) = guard.as_mut() {
                        rollback_savepoint_or_poison(active, &name).await;
                    }
                });
            } else if let Ok(mut guard) = self.context.inner.active_tx.try_lock()
                && let Some(active) = guard.as_mut()
            {
                tracing::warn!(
                    savepoint = %name,
                    "unit_of_work dropped without an active Tokio runtime; poisoning active transaction"
                );
                active.poisoned.get_or_insert_with(|| {
                    format!("savepoint `{name}` was dropped without a Tokio runtime for rollback")
                });
            }
        }
    }
}

fn release_active_transaction(active_tx: &SharedActiveTx) {
    if let Ok(mut guard) = active_tx.try_lock() {
        let dropped = guard.take();
        drop(guard);
        if let Some(active) = dropped
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = active.tx.rollback().await;
            });
        }
    } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let active_tx = Arc::clone(active_tx);
        handle.spawn(async move {
            let dropped = active_tx.lock().await.take();
            if let Some(active) = dropped {
                let _ = active.tx.rollback().await;
            }
        });
    }
}

async fn rollback_savepoint_on(tx: &mut DriverTransaction, name: &str) -> Result<()> {
    tx.execute_raw(&format!("ROLLBACK TO SAVEPOINT {name}"))
        .await?;
    tx.execute_raw(&format!("RELEASE SAVEPOINT {name}")).await?;
    Ok(())
}

pub(crate) struct ContextInner {
    pub(crate) pool: DbPool,
    pub(crate) tracker: Mutex<ChangeTracker>,
    pub(crate) active_tx: SharedActiveTx,
    model: OnceLock<Arc<ModelMetadata>>,
    pub(crate) filter_values: FilterValues,
    interceptors: RwLock<Interceptors>,
}

/// EF Core-like unit of work managing [`DbSet`] access, [`ChangeTracker`], explicit transactions/savepoints, and nested units of work.
#[derive(Clone)]
pub struct DbContext {
    pub(crate) inner: Arc<ContextInner>,
    query_tracking_behavior: QueryTrackingBehavior,
    auto_savepoints_enabled: bool,
}

impl DbContext {
    /// Creates a new [`DbContext`] backed by `pool` with a fresh [`ChangeTracker`].
    pub fn new(pool: DbPool) -> Self {
        Self {
            inner: Arc::new(ContextInner {
                pool,
                tracker: Mutex::new(ChangeTracker::new()),
                active_tx: Arc::new(AsyncMutex::new(None)),
                model: OnceLock::new(),
                filter_values: FilterValues::default(),
                interceptors: RwLock::new(Arc::from(Vec::new())),
            }),
            query_tracking_behavior: QueryTrackingBehavior::TrackAll,
            auto_savepoints_enabled: true,
        }
    }

    /// Adds a [`SaveChangesInterceptor`]; interceptors run in the order they were added.
    ///
    /// Contexts registered with `add_db_context` get the interceptors added to their options
    /// with `DbContextOptions::add_interceptor`.
    pub fn with_interceptor(self, interceptor: impl SaveChangesInterceptor) -> Self {
        self.add_interceptors(&[Arc::new(interceptor)]);
        self
    }

    pub(crate) fn add_interceptors(&self, added: &[Arc<dyn SaveChangesInterceptor>]) {
        if added.is_empty() {
            return;
        }
        let mut interceptors = self
            .inner
            .interceptors
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let mut all: Vec<_> = interceptors.iter().cloned().collect();
        all.extend(added.iter().cloned());
        *interceptors = Arc::from(all);
    }

    fn interceptors(&self) -> Interceptors {
        Arc::clone(
            &self
                .inner
                .interceptors
                .read()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    /// Sets a value that global query filters read through
    /// [`FilterContext`](crate::FilterContext), replacing any value of the same type.
    ///
    /// The value is shared by every handle (and `DbSet`) of this context. A scoped context
    /// usually gets it once per request, for example the signed-in user's tenant:
    ///
    /// ```ignore
    /// db.core().set_filter_value(TenantId(claims.tenant_id));
    /// ```
    pub fn set_filter_value<T: std::any::Any + Send + Sync>(&self, value: T) {
        self.inner.filter_values.set(value);
    }

    /// Attaches a built model to this context.
    pub fn with_model(self, model: Arc<ModelMetadata>) -> Self {
        let _ = self.inner.model.set(model);
        self
    }

    /// Fails with [`DataError::UnsupportedBackend`] when a [`CustomColumnType`](crate::CustomColumnType)
    /// in the model has no store type on this context's backend. `#[derive(DbContext)]`
    /// contexts call it when they are built.
    pub fn check_model_backend(&self) -> Result<()> {
        let Some(model) = self.model() else {
            return Ok(());
        };
        let backend = self.inner.pool.backend();
        for entity in &model.entities {
            for column in &entity.columns {
                if let Some(crate::ColumnType::Custom(custom)) = column.column_type
                    && custom.store_type(backend).is_none()
                {
                    return Err(DataError::UnsupportedBackend {
                        backend,
                        feature: custom.type_name(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Returns the context model, if one was built for this context.
    pub fn model(&self) -> Option<&ModelMetadata> {
        self.inner.model.get().map(Arc::as_ref)
    }

    /// Returns a clone of the context model handle, if present.
    pub fn model_arc(&self) -> Option<Arc<ModelMetadata>> {
        self.inner.model.get().cloned()
    }

    /// Sets the default [`QueryTrackingBehavior`] for queries started from this context.
    pub fn with_query_tracking_behavior(mut self, behavior: QueryTrackingBehavior) -> Self {
        self.query_tracking_behavior = behavior;
        self
    }

    /// Returns the default [`QueryTrackingBehavior`] for this context.
    pub fn query_tracking_behavior(&self) -> QueryTrackingBehavior {
        self.query_tracking_behavior
    }

    /// Updates the default [`QueryTrackingBehavior`] for this context.
    pub fn set_query_tracking_behavior(&mut self, behavior: QueryTrackingBehavior) {
        self.query_tracking_behavior = behavior;
    }

    /// Enables or disables automatic savepoints around [`DbContext::save_changes`] inside an explicit transaction.
    pub fn with_auto_savepoints(mut self, enabled: bool) -> Self {
        self.auto_savepoints_enabled = enabled;
        self
    }

    /// Returns `true` if automatic savepoints are enabled for [`DbContext::save_changes`] inside an active transaction.
    pub fn auto_savepoints_enabled(&self) -> bool {
        self.auto_savepoints_enabled
    }

    /// Enables or disables automatic savepoints around [`DbContext::save_changes`] inside an active transaction.
    pub fn set_auto_savepoints(&mut self, enabled: bool) {
        self.auto_savepoints_enabled = enabled;
    }

    /// Returns `true` if a transaction is currently active on this context.
    pub fn has_active_transaction(&self) -> bool {
        self.inner
            .active_tx
            .try_lock()
            .map(|guard| guard.is_some())
            .unwrap_or(true)
    }

    /// Returns the underlying [`DbPool`].
    pub fn pool(&self) -> &DbPool {
        &self.inner.pool
    }

    /// Returns an owned [`DbSet`] for entity type `E`.
    pub fn set<E: Entity>(&self) -> DbSet<E> {
        DbSet::new(
            self.clone(),
            self.query_tracking_behavior == QueryTrackingBehavior::TrackAll,
        )
    }

    /// Returns the total number of entities currently tracked in the [`ChangeTracker`].
    pub fn tracked_count(&self) -> usize {
        self.inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tracked_count()
    }

    /// Returns the tracked [`EntityState`] for entity `E` with primary key `key`, if tracked.
    pub fn state_of<E: Entity>(&self, key: &E::Key) -> Option<EntityState> {
        self.inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state_of::<E>(key)
    }

    /// Returns the number of tracked pending (`Added` / `Modified` / `Deleted`) changes.
    pub fn pending_changes(&self) -> usize {
        self.inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_count()
    }

    /// Clears all tracked entities from the [`ChangeTracker`].
    pub fn clear_tracker(&self) {
        self.inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// Executes raw SQL against the active transaction (if one is open) or the underlying pool.
    pub async fn execute_raw(&self, sql: &str) -> Result<u64> {
        let mut guard = self.inner.active_tx.lock().await;
        if let Some(active) = guard.as_mut() {
            ensure_not_poisoned(active)?;
            return active.tx.execute_raw(sql).await;
        }
        drop(guard);
        self.inner.pool.execute_raw(sql).await
    }

    fn accept_tracked_changes(&self) {
        self.inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .accept_all_changes();
    }

    /// Executes a bound statement on the active transaction, or the pool when none is open.
    pub(crate) async fn execute_bound(
        &self,
        sql: &str,
        values: SeaValues,
        table: &str,
        kind: CommandKind,
    ) -> Result<u64> {
        let interceptors = self.interceptors();
        let command = CommandEvent { sql, table, kind };
        interceptor::before_command(&interceptors, &command).await?;
        let rows = {
            let mut guard = self.inner.active_tx.lock().await;
            if let Some(active) = guard.as_mut() {
                ensure_not_poisoned(active)?;
                active.tx.execute_bound(sql, values).await?
            } else {
                drop(guard);
                self.inner.pool.execute_bound(sql, values).await?
            }
        };
        interceptor::after_command(&interceptors, &command, rows).await?;
        Ok(rows)
    }

    /// Runs a bound statement that returns rows, on the active transaction or the pool,
    /// reporting it to command interceptors like [`Self::execute_bound`].
    pub(crate) async fn fetch_command(
        &self,
        sql: &str,
        values: SeaValues,
        table: &str,
        kind: CommandKind,
    ) -> Result<Vec<crate::backend::DbRow>> {
        let interceptors = self.interceptors();
        let command = CommandEvent { sql, table, kind };
        interceptor::before_command(&interceptors, &command).await?;
        let rows = fetch_all_bound(&self.inner.pool, &self.inner.active_tx, sql, values).await?;
        interceptor::after_command(&interceptors, &command, rows.len() as u64).await?;
        Ok(rows)
    }

    /// Whether a transaction opened with [`Self::begin_transaction`] is active.
    pub(crate) async fn in_transaction(&self) -> bool {
        self.inner.active_tx.lock().await.is_some()
    }

    /// Opens an explicit database transaction on this [`DbContext`] (EF Core-style).
    ///
    /// Returns [`DataError::Transaction`] if a transaction is already active; use
    /// [`DbTransaction::create_savepoint`] or [`DbContext::unit_of_work`] for nested scopes.
    pub async fn begin_transaction(&self) -> Result<DbTransaction<'_>> {
        let mut guard = self.inner.active_tx.lock().await;
        if guard.is_some() {
            return Err(DataError::Transaction(
                "a transaction is already active on this DbContext; use create_savepoint() or unit_of_work() for nested scopes".to_string(),
            ));
        }

        let tx = self.inner.pool.begin_transaction().await?;
        *guard = Some(ActiveTransaction {
            tx,
            savepoint_seq: 0,
            poisoned: None,
        });

        Ok(DbTransaction {
            context: self,
            completed: false,
        })
    }

    /// Persists all pending tracked changes.
    ///
    /// When a transaction is already active on this [`DbContext`], executes the pending statements
    /// inside that transaction (wrapped in an automatic savepoint if `auto_savepoints_enabled` is
    /// `true`) without committing the outer transaction. Otherwise opens and commits a standalone
    /// transaction.
    pub async fn save_changes(&self) -> Result<usize> {
        let interceptors = self.interceptors();
        if interceptors.is_empty() {
            return self.save_pending(&interceptors).await;
        }
        let event = SaveChangesEvent::new(self);
        for interceptor in interceptors.iter() {
            interceptor.before_save(&event).await?;
        }
        let affected = self.save_pending(&interceptors).await?;
        for interceptor in interceptors.iter() {
            interceptor.after_save(&event, affected).await?;
        }
        Ok(affected)
    }

    async fn save_pending(&self, interceptors: &Interceptors) -> Result<usize> {
        let statements = {
            let tracker = self.inner.tracker.lock().unwrap_or_else(|p| p.into_inner());
            tracker.pending_statements(self.inner.pool.backend())
        };

        let mut active_guard = self.inner.active_tx.lock().await;
        if let Some(active) = active_guard.as_mut() {
            ensure_not_poisoned(active)?;
            if statements.is_empty() {
                // Entries marked modified without changes still become `Unchanged`.
                self.accept_tracked_changes();
                return Ok(0);
            }

            let auto_sp = if self.auto_savepoints_enabled {
                active.savepoint_seq += 1;
                let name = format!("rustnx_auto_sp_{}", active.savepoint_seq);
                active.tx.execute_raw(&format!("SAVEPOINT {name}")).await?;
                Some(name)
            } else {
                None
            };

            let mut total_affected = 0usize;
            for stmt in statements {
                let PendingStatement {
                    sql,
                    values,
                    state,
                    table,
                    key_repr,
                } = stmt;
                let command = CommandEvent {
                    sql: &sql,
                    table,
                    kind: CommandKind::for_state(state),
                };
                if let Err(err) = interceptor::before_command(interceptors, &command).await {
                    if let Some(name) = auto_sp {
                        rollback_savepoint_or_poison(active, &name).await;
                    }
                    return Err(err);
                }
                match active.tx.execute_bound(&sql, values).await {
                    Ok(rows_affected) => {
                        let affected = rows_affected as usize;
                        if matches!(state, EntityState::Modified | EntityState::Deleted)
                            && affected == 0
                        {
                            if let Some(name) = auto_sp {
                                rollback_savepoint_or_poison(active, &name).await;
                            }
                            return Err(concurrency_conflict_error(state, table, &key_repr));
                        }
                        if let Err(err) =
                            interceptor::after_command(interceptors, &command, rows_affected).await
                        {
                            if let Some(name) = auto_sp {
                                rollback_savepoint_or_poison(active, &name).await;
                            }
                            return Err(err);
                        }
                        total_affected += affected;
                    }
                    Err(err) => {
                        if let Some(name) = auto_sp {
                            rollback_savepoint_or_poison(active, &name).await;
                        }
                        return Err(err);
                    }
                }
            }

            if let Some(name) = auto_sp {
                active
                    .tx
                    .execute_raw(&format!("RELEASE SAVEPOINT {name}"))
                    .await?;
            }
            drop(active_guard);

            self.inner
                .tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .accept_all_changes();

            return Ok(total_affected);
        }
        drop(active_guard);

        if statements.is_empty() {
            self.accept_tracked_changes();
            return Ok(0);
        }

        let mut tx = self.inner.pool.begin_transaction().await?;
        let mut total_affected = 0usize;

        for stmt in statements {
            let PendingStatement {
                sql,
                values,
                state,
                table,
                key_repr,
            } = stmt;
            let command = CommandEvent {
                sql: &sql,
                table,
                kind: CommandKind::for_state(state),
            };
            // Errors return early and drop `tx`, which rolls the save back.
            interceptor::before_command(interceptors, &command).await?;
            let rows_affected = tx.execute_bound(&sql, values).await?;
            let affected = rows_affected as usize;
            if matches!(state, EntityState::Modified | EntityState::Deleted) && affected == 0 {
                return Err(concurrency_conflict_error(state, table, &key_repr));
            }
            interceptor::after_command(interceptors, &command, rows_affected).await?;
            total_affected += affected;
        }

        tx.commit().await?;

        self.inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .accept_all_changes();

        Ok(total_affected)
    }

    /// Runs `work` inside a participating Unit of Work.
    ///
    /// - If no transaction is active on this [`DbContext`], opens a new SQL transaction, flushes
    ///   pending [`ChangeTracker`] changes via [`DbContext::save_changes`], and commits on `Ok`.
    /// - If a transaction is already active (nested call), creates an internal `SAVEPOINT` and
    ///   checkpoints [`ChangeTracker`]. If `work` or flushing returns `Err`, rolls back only to
    ///   the savepoint and restores [`ChangeTracker`] to its pre-scope state without aborting the
    ///   outer Unit of Work.
    pub async fn unit_of_work<'a, T, E, F, Fut>(&'a self, work: F) -> std::result::Result<T, E>
    where
        E: From<DataError>,
        F: FnOnce(&'a DbContext) -> Fut,
        Fut: Future<Output = std::result::Result<T, E>>,
    {
        let snapshot = {
            let tracker = self.inner.tracker.lock().unwrap_or_else(|p| p.into_inner());
            tracker.snapshot()
        };

        let (owns_transaction, savepoint_name) = {
            let mut guard = self.inner.active_tx.lock().await;
            if let Some(active) = guard.as_mut() {
                ensure_not_poisoned(active).map_err(E::from)?;
                active.savepoint_seq += 1;
                let name = format!("rustnx_uow_{}", active.savepoint_seq);
                active.tx.execute_raw(&format!("SAVEPOINT {name}")).await?;
                (false, Some(name))
            } else {
                let tx = self.inner.pool.begin_transaction().await?;
                *guard = Some(ActiveTransaction {
                    tx,
                    savepoint_seq: 0,
                    poisoned: None,
                });
                (true, None)
            }
        };

        let mut drop_guard =
            UowDropGuard::new(self, snapshot, savepoint_name.clone(), owns_transaction);

        let outcome = work(self).await;
        match outcome {
            Ok(value) => match self.save_changes().await {
                Ok(_) => {
                    if owns_transaction {
                        let taken = self.inner.active_tx.lock().await.take();
                        drop_guard.disarm();
                        if let Some(active) = taken {
                            if let Some(reason) = active.poisoned {
                                if let Err(rb_err) = active.tx.rollback().await {
                                    tracing::warn!(
                                        error = %rb_err,
                                        "failed to roll back poisoned transaction"
                                    );
                                }
                                if let Some(snap) = drop_guard.take_snapshot() {
                                    self.inner
                                        .tracker
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .restore(snap);
                                }
                                return Err(E::from(DataError::Transaction(format!(
                                    "active transaction is poisoned and was rolled back: {reason}"
                                ))));
                            }
                            if let Err(err) = active.tx.commit().await {
                                if let Some(snap) = drop_guard.take_snapshot() {
                                    self.inner
                                        .tracker
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .restore(snap);
                                }
                                return Err(E::from(err));
                            }
                        }
                    } else if let Some(name) = savepoint_name {
                        let mut guard = self.inner.active_tx.lock().await;
                        if let Some(active) = guard.as_mut() {
                            if let Err(err) = ensure_not_poisoned(active) {
                                drop(guard);
                                drop_guard.disarm();
                                if let Some(snap) = drop_guard.take_snapshot() {
                                    self.inner
                                        .tracker
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .restore(snap);
                                }
                                return Err(E::from(err));
                            }
                            if let Err(err) = active
                                .tx
                                .execute_raw(&format!("RELEASE SAVEPOINT {name}"))
                                .await
                            {
                                rollback_savepoint_or_poison(active, &name).await;
                                drop(guard);
                                drop_guard.disarm();
                                if let Some(snap) = drop_guard.take_snapshot() {
                                    self.inner
                                        .tracker
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .restore(snap);
                                }
                                return Err(E::from(err));
                            }
                        }
                        drop_guard.disarm();
                    }
                    Ok(value)
                }
                Err(save_err) => {
                    self.abort_uow_scope(&mut drop_guard, owns_transaction, savepoint_name)
                        .await;
                    Err(E::from(save_err))
                }
            },
            Err(err) => {
                self.abort_uow_scope(&mut drop_guard, owns_transaction, savepoint_name)
                    .await;
                Err(err)
            }
        }
    }

    async fn abort_uow_scope(
        &self,
        drop_guard: &mut UowDropGuard<'_>,
        owns_transaction: bool,
        savepoint_name: Option<String>,
    ) {
        if owns_transaction {
            let taken = self.inner.active_tx.lock().await.take();
            if let Some(active) = taken
                && let Err(err) = active.tx.rollback().await
            {
                tracing::warn!(error = %err, "failed to roll back aborted unit_of_work transaction");
            }
        } else if let Some(name) = savepoint_name {
            let mut guard = self.inner.active_tx.lock().await;
            if let Some(active) = guard.as_mut() {
                rollback_savepoint_or_poison(active, &name).await;
            }
        }

        if let Some(snap) = drop_guard.take_snapshot() {
            self.inner
                .tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .restore(snap);
        }
        drop_guard.disarm();
    }

    /// Runs `work` inside an isolated [`DbContext`] with its own [`ChangeTracker`] and
    /// independent database transaction (`RequiresNew` semantics).
    ///
    /// Committing or rolling back this scope does not affect any active transaction on `self`.
    pub async fn unit_of_work_new<T, E, F, Fut>(&self, work: F) -> std::result::Result<T, E>
    where
        E: From<DataError>,
        F: FnOnce(Arc<DbContext>) -> Fut,
        Fut: Future<Output = std::result::Result<T, E>>,
    {
        let mut isolated_context = DbContext::new(self.inner.pool.clone())
            .with_query_tracking_behavior(self.query_tracking_behavior)
            .with_auto_savepoints(self.auto_savepoints_enabled);
        if let Some(model) = self.model_arc() {
            isolated_context = isolated_context.with_model(model);
        }
        isolated_context
            .inner
            .filter_values
            .copy_from(&self.inner.filter_values);
        isolated_context.add_interceptors(&self.interceptors());
        let isolated = Arc::new(isolated_context);

        let tx = isolated
            .inner
            .pool
            .begin_transaction()
            .await
            .map_err(E::from)?;
        *isolated.inner.active_tx.lock().await = Some(ActiveTransaction {
            tx,
            savepoint_seq: 0,
            poisoned: None,
        });

        let outcome = work(Arc::clone(&isolated)).await;
        match outcome {
            Ok(value) => match isolated.save_changes().await {
                Ok(_) => {
                    if let Some(active) = isolated.inner.active_tx.lock().await.take() {
                        if let Some(reason) = active.poisoned {
                            let _ = active.tx.rollback().await;
                            return Err(E::from(DataError::Transaction(format!(
                                "active transaction is poisoned and was rolled back: {reason}"
                            ))));
                        }
                        active.tx.commit().await.map_err(E::from)?;
                    }
                    Ok(value)
                }
                Err(err) => {
                    if let Some(active) = isolated.inner.active_tx.lock().await.take() {
                        let _ = active.tx.rollback().await;
                    }
                    Err(E::from(err))
                }
            },
            Err(err) => {
                if let Some(active) = isolated.inner.active_tx.lock().await.take() {
                    let _ = active.tx.rollback().await;
                }
                Err(err)
            }
        }
    }
}

/// Base trait implemented by `#[derive(DbContext)]` application contexts.
pub trait DbContextBase: Sized {
    /// Builds the derived context around `core`, applying model configuration once per type.
    fn new(core: DbContext) -> Result<Self>;

    /// Returns the underlying core context handle.
    fn core(&self) -> &DbContext;

    /// Returns the underlying database pool.
    fn pool(&self) -> &DbPool {
        self.core().pool()
    }

    /// Returns an owned [`DbSet`] for entity type `E`.
    fn set<E: Entity>(&self) -> DbSet<E> {
        self.core().set::<E>()
    }

    /// Returns the built model for this context, if available.
    fn model(&self) -> Option<&ModelMetadata> {
        self.core().model()
    }
}

/// Explicit database transaction handle bound to a [`DbContext`].
///
/// Dropping a `DbTransaction` without calling [`DbTransaction::commit`] rolls back the
/// underlying transaction.
pub struct DbTransaction<'a> {
    context: &'a DbContext,
    completed: bool,
}

impl DbTransaction<'_> {
    /// Creates a named SQL `SAVEPOINT` inside this transaction.
    pub async fn create_savepoint(&self, name: &str) -> Result<()> {
        if self.completed {
            return Err(DataError::Transaction(
                "transaction has already completed".to_string(),
            ));
        }
        validate_savepoint_name(name)?;
        let mut guard = self.context.inner.active_tx.lock().await;
        let active = guard
            .as_mut()
            .ok_or_else(|| DataError::Transaction("no active transaction".to_string()))?;
        ensure_not_poisoned(active)?;
        active.tx.execute_raw(&format!("SAVEPOINT {name}")).await?;
        Ok(())
    }

    /// Rolls back the transaction to a previously created `SAVEPOINT`.
    pub async fn rollback_to_savepoint(&self, name: &str) -> Result<()> {
        if self.completed {
            return Err(DataError::Transaction(
                "transaction has already completed".to_string(),
            ));
        }
        validate_savepoint_name(name)?;
        let mut guard = self.context.inner.active_tx.lock().await;
        let active = guard
            .as_mut()
            .ok_or_else(|| DataError::Transaction("no active transaction".to_string()))?;
        ensure_not_poisoned(active)?;
        active
            .tx
            .execute_raw(&format!("ROLLBACK TO SAVEPOINT {name}"))
            .await?;
        Ok(())
    }

    /// Releases a previously created `SAVEPOINT`.
    pub async fn release_savepoint(&self, name: &str) -> Result<()> {
        if self.completed {
            return Err(DataError::Transaction(
                "transaction has already completed".to_string(),
            ));
        }
        validate_savepoint_name(name)?;
        let mut guard = self.context.inner.active_tx.lock().await;
        let active = guard
            .as_mut()
            .ok_or_else(|| DataError::Transaction("no active transaction".to_string()))?;
        ensure_not_poisoned(active)?;
        active
            .tx
            .execute_raw(&format!("RELEASE SAVEPOINT {name}"))
            .await?;
        Ok(())
    }

    /// Commits the transaction.
    pub async fn commit(mut self) -> Result<()> {
        self.completed = true;
        let active = self
            .context
            .inner
            .active_tx
            .lock()
            .await
            .take()
            .ok_or_else(|| DataError::Transaction("no active transaction".to_string()))?;
        if let Some(reason) = active.poisoned {
            let _ = active.tx.rollback().await;
            return Err(DataError::Transaction(format!(
                "active transaction is poisoned and was rolled back: {reason}"
            )));
        }
        active.tx.commit().await?;
        Ok(())
    }

    /// Rolls back the transaction.
    pub async fn rollback(mut self) -> Result<()> {
        self.completed = true;
        let active = self
            .context
            .inner
            .active_tx
            .lock()
            .await
            .take()
            .ok_or_else(|| DataError::Transaction("no active transaction".to_string()))?;
        active.tx.rollback().await?;
        Ok(())
    }
}

impl Drop for DbTransaction<'_> {
    fn drop(&mut self) {
        if !self.completed {
            release_active_transaction(&self.context.inner.active_tx);
        }
    }
}

pub(crate) async fn fetch_all_bound(
    pool: &DbPool,
    active_tx: &SharedActiveTx,
    sql: &str,
    values: SeaValues,
) -> Result<Vec<DbRow>> {
    let mut guard = active_tx.lock().await;
    if let Some(active) = guard.as_mut() {
        ensure_not_poisoned(active)?;
        return active.tx.fetch_all_bound(sql, values).await;
    }
    drop(guard);
    pool.fetch_all_bound(sql, values).await
}

pub(crate) async fn fetch_optional_bound(
    pool: &DbPool,
    active_tx: &SharedActiveTx,
    sql: &str,
    values: SeaValues,
) -> Result<Option<DbRow>> {
    let mut guard = active_tx.lock().await;
    if let Some(active) = guard.as_mut() {
        ensure_not_poisoned(active)?;
        return active.tx.fetch_optional_bound(sql, values).await;
    }
    drop(guard);
    pool.fetch_optional_bound(sql, values).await
}

/// Rows buffered between the database reader task and a [`RowStream`] consumer.
const STREAM_BUFFER: usize = 32;

type ProducerFuture = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

/// Stream of decoded rows read incrementally from the database.
///
/// Nothing runs until the stream is first polled. Rows are read by a background task and
/// handed over through a bounded channel, so at most [`STREAM_BUFFER`] decoded rows are held
/// in memory. Dropping the stream stops the reader and releases its connection. Inside an
/// explicit transaction the stream holds the transaction until it is consumed or dropped.
pub(crate) struct RowStream<T> {
    producer: Option<ProducerFuture>,
    rx: tokio::sync::mpsc::Receiver<Result<T>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl<T> futures_core::Stream for RowStream<T> {
    type Item = Result<T>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(producer) = this.producer.take() {
            this.task = Some(tokio::spawn(producer));
        }
        this.rx.poll_recv(cx)
    }
}

impl<T> Drop for RowStream<T> {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Streams the rows of a bound query through `decode`, using the active transaction when
/// one is open and the pool otherwise. Decoding stops at the first error, which is yielded.
pub(crate) fn stream_bound<T, F>(
    context: DbContext,
    sql: String,
    values: SeaValues,
    mut decode: F,
) -> RowStream<T>
where
    T: Send + 'static,
    F: FnMut(&DbRow) -> Result<T> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(STREAM_BUFFER);
    let producer = async move {
        let mut guard = context.inner.active_tx.lock().await;
        if let Some(active) = guard.as_mut() {
            if let Err(err) = ensure_not_poisoned(active) {
                let _ = tx.send(Err(err)).await;
                return;
            }
            let rows = active.tx.fetch_stream_bound(&sql, values);
            forward_rows(rows, &tx, &mut decode).await;
            return;
        }
        drop(guard);
        let rows = context.inner.pool.fetch_stream_bound(&sql, values);
        forward_rows(rows, &tx, &mut decode).await;
    };
    RowStream {
        producer: Some(Box::pin(producer)),
        rx,
        task: None,
    }
}

async fn forward_rows<S, T, F>(
    mut rows: S,
    tx: &tokio::sync::mpsc::Sender<Result<T>>,
    decode: &mut F,
) where
    S: futures_core::Stream<Item = Result<DbRow>> + Unpin,
    F: FnMut(&DbRow) -> Result<T>,
{
    loop {
        let next = std::future::poll_fn(|cx| std::pin::Pin::new(&mut rows).poll_next(cx)).await;
        let item = match next {
            None => return,
            Some(Ok(row)) => decode(&row),
            Some(Err(err)) => Err(err),
        };
        let failed = item.is_err();
        if tx.send(item).await.is_err() || failed {
            return;
        }
    }
}

/// Extension methods on [`ServiceCollection`] for registering [`DbPool`] and [`DbContext`].
pub trait DataServiceCollectionExt {
    /// Registers `T`'s options, type-keyed [`ContextPool`], and a scoped context.
    ///
    /// `T` is a `#[derive(DbContext)]` application context, or the plain [`DbContext`]
    /// (`()` is also accepted and uses the untyped [`DbContextOptions`]); a plain context gets
    /// a singleton [`DbPool`] and a scoped [`DbContext`].
    ///
    /// ```no_run
    /// # use rustnx_data::{DataServiceCollectionExt, DbContext};
    /// # use rustnx_hosting::ServiceCollection;
    /// # let mut services = ServiceCollection::new();
    /// services.add_db_context::<DbContext>(|options| {
    ///     options.connection_string = "postgres://localhost/app".to_string();
    /// });
    /// ```
    fn add_db_context<T>(
        &mut self,
        configure: impl Fn(&mut DbContextOptions<T>) + Send + Sync + 'static,
    ) -> &mut Self
    where
        T: DbContextRegistration;

    /// Binds `T`'s options from `Configuration` section `section`, registering a
    /// type-keyed [`ContextPool`] and a scoped context.
    fn add_db_context_from_configuration<T>(&mut self, section: impl Into<String>) -> &mut Self
    where
        T: DbContextRegistration;
}

impl DataServiceCollectionExt for ServiceCollection {
    fn add_db_context<T>(
        &mut self,
        configure: impl Fn(&mut DbContextOptions<T>) + Send + Sync + 'static,
    ) -> &mut Self
    where
        T: DbContextRegistration,
    {
        self.add_options::<DbContextOptions<T>>()
            .configure(configure);
        T::register(self);
        self
    }

    fn add_db_context_from_configuration<T>(&mut self, section: impl Into<String>) -> &mut Self
    where
        T: DbContextRegistration,
    {
        self.add_options::<DbContextOptions<T>>()
            .bind_configuration(section);
        T::register(self);
        self
    }
}

/// Context type registration hook used by [`DataServiceCollectionExt`].
///
/// Implemented for `()` (the untyped path) and for every [`DbContextBase`] context.
#[doc(hidden)]
pub trait DbContextRegistration: Sized + Send + Sync + 'static {
    /// Registers the pool and scoped context for this type.
    fn register(services: &mut ServiceCollection);
}

impl DbContextRegistration for () {
    fn register(services: &mut ServiceCollection) {
        register_untyped_context::<()>(services);
    }
}

/// `add_db_context::<DbContext>(...)` registers the plain context, configured by
/// `DbContextOptions<DbContext>` (ASP.NET Core `AddDbContext<DbContext>`).
impl DbContextRegistration for DbContext {
    fn register(services: &mut ServiceCollection) {
        register_untyped_context::<DbContext>(services);
    }
}

impl<T> DbContextRegistration for T
where
    T: DbContextBase + Send + Sync + 'static,
{
    fn register(services: &mut ServiceCollection) {
        register_typed_context::<T>(services);
    }
}

fn map_data_error(err: DataError) -> rustnx_hosting::DiError {
    match err {
        DataError::Di(di) => di,
        other => rustnx_hosting::DiError::Host(other.to_string()),
    }
}

/// Registers a singleton [`DbPool`] and a scoped plain [`DbContext`] configured by
/// `DbContextOptions<M>` (`M` is `()` or [`DbContext`]).
fn register_untyped_context<M: Send + Sync + 'static>(services: &mut ServiceCollection) {
    services.add_singleton(|ctx| {
        let options = ctx.get::<Options<DbContextOptions<M>>>()?;
        DbPool::connect_lazy_typed(options.value()).map_err(map_data_error)
    });

    services.add_scoped(|ctx| {
        let pool = ctx.get::<DbPool>()?;
        let options = ctx.get::<Options<DbContextOptions<M>>>()?;
        let context = DbContext::new((*pool).clone())
            .with_query_tracking_behavior(options.query_tracking_behavior);
        context.add_interceptors(options.interceptors());
        Ok(context)
    });
}

fn register_typed_context<T>(services: &mut ServiceCollection)
where
    T: DbContextBase + Send + Sync + 'static,
{
    services.add_singleton(|ctx| {
        let options = ctx.get::<Options<DbContextOptions<T>>>()?;
        let pool = DbPool::connect_lazy_typed(options.value()).map_err(map_data_error)?;
        Ok(ContextPool::<T>::new(pool))
    });

    services.add_scoped(|ctx| {
        let pool = ctx.get::<ContextPool<T>>()?;
        let options = ctx.get::<Options<DbContextOptions<T>>>()?;
        let core = DbContext::new(pool.pool().clone())
            .with_query_tracking_behavior(options.query_tracking_behavior);
        core.add_interceptors(options.interceptors());
        T::new(core).map_err(map_data_error)
    });
}

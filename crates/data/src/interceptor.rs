//! `SaveChangesInterceptor`: hooks around `save_changes` and every write command.

use std::any::TypeId;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use sea_query::Value;

use crate::column::Column;
use crate::context::DbContext;
use crate::entity::Entity;
use crate::error::{DataError, Result};
use crate::tracker::{EntityState, TrackedEntry};
use crate::value::ColumnInput;

/// Future returned by [`SaveChangesInterceptor`] hooks.
pub type InterceptorFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

fn ready<'a>() -> InterceptorFuture<'a> {
    Box::pin(std::future::ready(Ok(())))
}

/// Hooks around [`DbContext::save_changes`](struct@crate::DbContext) and the write commands
/// it, `upsert`, `execute_update`, and `execute_delete` send (EF Core
/// `SaveChangesInterceptor` and `DbCommandInterceptor`).
///
/// Interceptors run in registration order. Every hook has a default that does nothing, so
/// an implementation overrides only what it needs. An error from `before_save` cancels the
/// save before any statement runs; an error from `before_command` cancels the command and
/// rolls back the save it belongs to.
///
/// Command hooks run while the command's connection or transaction is held: they must not
/// use the same context.
///
/// ```ignore
/// struct CountWrites(AtomicUsize);
///
/// impl SaveChangesInterceptor for CountWrites {
///     fn after_command<'a>(&'a self, _: &'a CommandEvent<'a>, rows: u64) -> InterceptorFuture<'a> {
///         self.0.fetch_add(rows as usize, Ordering::Relaxed);
///         Box::pin(async { Ok(()) })
///     }
/// }
///
/// services.add_db_context::<AppDbContext>(|o| { o.add_interceptor(CountWrites::default()); });
/// ```
pub trait SaveChangesInterceptor: Send + Sync + 'static {
    /// Called by `save_changes` before it computes and sends its statements.
    fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        let _ = event;
        ready()
    }

    /// Called after `save_changes` committed, with the number of affected rows.
    ///
    /// An error is returned from `save_changes`, but the changes are already committed.
    fn after_save<'a>(
        &'a self,
        event: &'a SaveChangesEvent<'a>,
        rows_affected: usize,
    ) -> InterceptorFuture<'a> {
        let _ = (event, rows_affected);
        ready()
    }

    /// Called before each write command is sent.
    fn before_command<'a>(&'a self, command: &'a CommandEvent<'a>) -> InterceptorFuture<'a> {
        let _ = command;
        ready()
    }

    /// Called after each write command succeeded, with the rows it affected.
    fn after_command<'a>(
        &'a self,
        command: &'a CommandEvent<'a>,
        rows_affected: u64,
    ) -> InterceptorFuture<'a> {
        let _ = (command, rows_affected);
        ready()
    }
}

/// A tracked change about to be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PendingChange {
    /// Table of the entity.
    pub table: &'static str,
    /// `Added`, `Modified`, or `Deleted`.
    pub state: EntityState,
    /// The entity key, formatted with `Debug`.
    pub key: String,
}

/// What a `save_changes` call is about to save.
pub struct SaveChangesEvent<'a> {
    pub(crate) context: &'a DbContext,
    pub(crate) changes: Mutex<Vec<PendingChange>>,
}

impl<'a> SaveChangesEvent<'a> {
    pub(crate) fn new(context: &'a DbContext) -> Self {
        let event = Self {
            context,
            changes: Mutex::new(Vec::new()),
        };
        event.refresh_changes();
        event
    }

    /// The context being saved.
    pub fn context(&self) -> &'a DbContext {
        self.context
    }

    /// Tracked changes in save order, as of the last [`for_each_entry`](Self::for_each_entry)
    /// call. Entities marked modified without changes are included, although they send no
    /// statement.
    pub fn changes(&self) -> Vec<PendingChange> {
        self.lock_changes().clone()
    }

    /// Visits every pending tracked entity in save order and lets `visit` change it before
    /// it is saved (EF Core `ChangeTracker.Entries()` in `SavingChanges`): set audit columns,
    /// or turn a delete into a soft delete.
    ///
    /// ```ignore
    /// event.for_each_entry(|entry| {
    ///     if entry.state() == EntityState::Deleted && entry.has_column("deleted_at") {
    ///         entry.set_state(EntityState::Modified)?;
    ///         entry.set("deleted_at", now)?;
    ///     }
    ///     if entry.has_column("updated_at") {
    ///         entry.set("updated_at", now)?;
    ///     }
    ///     Ok(())
    /// })?;
    /// ```
    ///
    /// Changes apply to the tracked values that are saved; the caller's entity structs are
    /// copies and do not see them. Call it from `before_save`: after the save the entries
    /// are no longer pending. An error from `visit` stops the walk and is returned.
    pub fn for_each_entry(
        &self,
        mut visit: impl FnMut(&mut EntityEntryMut<'_>) -> Result<()>,
    ) -> Result<()> {
        let result = self
            .context
            .inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .for_each_pending(|entry, key| visit(&mut EntityEntryMut { entry, key }));
        self.refresh_changes();
        result
    }

    fn refresh_changes(&self) {
        let changes = self
            .context
            .inner
            .tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_changes();
        *self.lock_changes() = changes;
    }

    fn lock_changes(&self) -> std::sync::MutexGuard<'_, Vec<PendingChange>> {
        self.changes.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A pending tracked entity that a [`SaveChangesInterceptor`] can change before it is saved.
pub struct EntityEntryMut<'a> {
    entry: &'a mut dyn TrackedEntry,
    key: &'a str,
}

impl EntityEntryMut<'_> {
    /// Table of the entity.
    pub fn table(&self) -> &'static str {
        self.entry.table()
    }

    /// `Added`, `Modified`, or `Deleted`.
    pub fn state(&self) -> EntityState {
        self.entry.state()
    }

    /// The entity key, formatted with `Debug`.
    pub fn key(&self) -> &str {
        self.key
    }

    /// Whether the entry is an `E`.
    pub fn is<E: Entity>(&self) -> bool {
        self.entry.entity_type() == TypeId::of::<E>()
    }

    /// Whether the entity maps `column`.
    pub fn has_column(&self, column: &str) -> bool {
        self.entry.columns().contains(&column)
    }

    /// Current value of `column`, or `None` when it is not mapped or the entity was removed
    /// by key.
    pub fn current_value(&self, column: &str) -> Option<&Value> {
        self.entry.current_value(column)
    }

    /// Sets the value of a mapped, non-key column.
    ///
    /// The value type is not checked against the column; prefer
    /// [`set_column`](Self::set_column) when the entity type is known.
    pub fn set(&mut self, column: &str, value: impl Into<Value>) -> Result<()> {
        self.entry
            .set_current_value(column, value.into())
            .map_err(DataError::InvalidEntity)
    }

    /// Sets a typed column of an `E`; fails when the entry is not an `E`.
    pub fn set_column<E, T>(
        &mut self,
        column: Column<E, T>,
        value: impl Into<T::Input>,
    ) -> Result<()>
    where
        E: Entity,
        T: ColumnInput,
    {
        if !self.is::<E>() {
            return Err(DataError::InvalidEntity(format!(
                "entry for table '{}' is not a `{}`",
                self.table(),
                std::any::type_name::<E>()
            )));
        }
        self.set(column.name(), T::input_to_value(value.into()))
    }

    /// Changes the entry's state.
    ///
    /// Allowed: `Deleted` to `Modified` (a soft delete; a tracked entity then writes only
    /// the columns that change) and `Modified` to `Deleted`. Entries removed by key carry no
    /// values and cannot become `Modified`. Added entities cannot change state, and no entry
    /// can become `Unchanged`: its unsaved values would then be taken as saved.
    pub fn set_state(&mut self, state: EntityState) -> Result<()> {
        let current = self.entry.state();
        let allowed = match (current, state) {
            (from, to) if from == to => true,
            (EntityState::Added, _) | (_, EntityState::Added) => false,
            (EntityState::Deleted, EntityState::Modified) => self.entry.has_values(),
            (EntityState::Modified, EntityState::Deleted) => true,
            _ => false,
        };
        if !allowed {
            return Err(DataError::InvalidEntity(format!(
                "cannot change the '{}' entry for key {} from {current:?} to {state:?}",
                self.table(),
                self.key
            )));
        }
        self.entry.set_state(state);
        Ok(())
    }
}

/// Kind of write command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandKind {
    /// `INSERT` of an added entity.
    Insert,
    /// `UPDATE` of a modified entity.
    Update,
    /// `DELETE` of a deleted entity.
    Delete,
    /// `DbSet::upsert` / `upsert_many`.
    Upsert,
    /// `DbQuery::execute_update`.
    ExecuteUpdate,
    /// `DbQuery::execute_delete`.
    ExecuteDelete,
    /// `DbContext::sql_execute`.
    Sql,
}

impl CommandKind {
    pub(crate) fn for_state(state: EntityState) -> Self {
        match state {
            EntityState::Added => Self::Insert,
            EntityState::Deleted => Self::Delete,
            EntityState::Modified | EntityState::Unchanged => Self::Update,
        }
    }
}

/// A write command about to be sent, or just sent.
#[derive(Debug, Clone, Copy)]
pub struct CommandEvent<'a> {
    /// SQL text with placeholders for bound values.
    pub sql: &'a str,
    /// Table the command writes.
    pub table: &'a str,
    /// What produced the command.
    pub kind: CommandKind,
}

/// Registered interceptors of a context.
pub(crate) type Interceptors = Arc<[Arc<dyn SaveChangesInterceptor>]>;

pub(crate) async fn before_command(
    interceptors: &Interceptors,
    event: &CommandEvent<'_>,
) -> Result<()> {
    for interceptor in interceptors.iter() {
        interceptor.before_command(event).await?;
    }
    Ok(())
}

pub(crate) async fn after_command(
    interceptors: &Interceptors,
    event: &CommandEvent<'_>,
    rows_affected: u64,
) -> Result<()> {
    for interceptor in interceptors.iter() {
        interceptor.after_command(event, rows_affected).await?;
    }
    Ok(())
}

use std::any::TypeId;
use std::collections::HashMap;
use std::marker::PhantomData;

use sea_query::{Expr, Query, SimpleExpr, Values as SeaValues};
use serde::Deserialize;

use crate::backend::DbBackend;
use crate::entity::{Entity, col};

/// Default change-tracking behavior for queries executed against a [`DbContext`](struct@crate::DbContext).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryTrackingBehavior {
    /// Attach loaded entities to [`ChangeTracker`] as `Unchanged` (the default).
    #[default]
    #[serde(alias = "TrackAll")]
    TrackAll,
    /// Do not attach loaded entities to [`ChangeTracker`] unless `.as_tracking()` is called.
    #[serde(alias = "NoTracking")]
    NoTracking,
}

/// Tracking state of an entity inside [`ChangeTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityState {
    Added,
    Unchanged,
    Modified,
    Deleted,
}

pub(crate) struct PendingStatement {
    pub(crate) sql: String,
    pub(crate) values: SeaValues,
    pub(crate) state: EntityState,
    pub(crate) table: &'static str,
    pub(crate) key_repr: String,
}

pub(crate) trait TrackedEntry: Send + Sync {
    fn clone_box(&self) -> Box<dyn TrackedEntry>;
    fn state(&self) -> EntityState;
    fn set_state(&mut self, state: EntityState);
    /// Marks the entry `Unchanged` and takes its current values as the new originals.
    fn accept(&mut self);
    /// Replaces the entry's current values with `other`'s, keeping the known originals.
    fn update_from(&mut self, other: Box<dyn TrackedEntry>);
    fn as_any(&self) -> &dyn std::any::Any;
    fn table(&self) -> &'static str;
    fn entity_type(&self) -> TypeId;
    fn columns(&self) -> &'static [&'static str];
    /// Current value of `column`; `None` for unknown columns or key-only entries.
    fn current_value(&self, column: &str) -> Option<&sea_query::Value>;
    /// Sets the current value of a non-key column.
    fn set_current_value(
        &mut self,
        column: &str,
        value: sea_query::Value,
    ) -> std::result::Result<(), String>;
    /// Whether the entry carries column values (entries removed by key do not).
    fn has_values(&self) -> bool;
    fn build_statement(&self, backend: DbBackend, key_repr: &str) -> Option<PendingStatement>;
}

struct EntityEntry<E: Entity> {
    table: &'static str,
    key_columns: Vec<&'static str>,
    key_values: Vec<sea_query::Value>,
    columns: &'static [&'static str],
    values: Vec<sea_query::Value>,
    /// Column values when the entity was loaded or last saved; `None` for entities that were
    /// added, or updated without being tracked first (all columns are then written).
    original: Option<Vec<sea_query::Value>>,
    /// Indexes into `columns` of the `#[concurrency_token]` columns.
    tokens: Vec<usize>,
    state: EntityState,
    _marker: PhantomData<fn() -> E>,
}

fn concurrency_token_indexes<E: Entity>() -> Vec<usize> {
    let metadata = E::metadata();
    E::columns()
        .iter()
        .enumerate()
        .filter(|(_, name)| {
            metadata
                .columns
                .iter()
                .any(|column| column.name == **name && column.concurrency_token)
        })
        .map(|(index, _)| index)
        .collect()
}

fn equals(column: &str, value: &sea_query::Value) -> SimpleExpr {
    if is_null(value) {
        Expr::col(col(column)).is_null()
    } else {
        Expr::col(col(column)).eq(value.clone())
    }
}

/// Whether `value` is SQL `NULL` (a `None` of any type).
pub(crate) fn is_null(value: &sea_query::Value) -> bool {
    use sea_query::Value as V;
    matches!(
        value,
        V::Bool(None)
            | V::TinyInt(None)
            | V::SmallInt(None)
            | V::Int(None)
            | V::BigInt(None)
            | V::TinyUnsigned(None)
            | V::SmallUnsigned(None)
            | V::Unsigned(None)
            | V::BigUnsigned(None)
            | V::Float(None)
            | V::Double(None)
            | V::String(None)
            | V::Char(None)
            | V::Bytes(None)
    )
}

impl<E: Entity> EntityEntry<E> {
    fn from_entity(entity: &E, state: EntityState) -> Self {
        let values = entity.to_values();
        let original = (state == EntityState::Unchanged).then(|| values.clone());
        Self {
            table: E::TABLE_NAME,
            key_columns: E::key_columns(),
            key_values: E::key_values(&entity.key()),
            columns: E::columns(),
            values,
            original,
            tokens: concurrency_token_indexes::<E>(),
            state,
            _marker: PhantomData,
        }
    }

    /// `WHERE key = ... [AND token = original token]`.
    fn identity_where(&self) -> SimpleExpr {
        let mut key = self.key_columns.iter().zip(self.key_values.iter());
        let (column, value) = key
            .next()
            .expect("entity must have at least one key column");
        let mut expr = Expr::col(col(column)).eq(value.clone());
        for (column, value) in key {
            expr = expr.and(Expr::col(col(column)).eq(value.clone()));
        }
        // The token the database must still hold: the loaded value when tracked, otherwise
        // the value the caller supplied (EF Core treats a detached entity's token as original).
        let token_source = self.original.as_ref().unwrap_or(&self.values);
        for &index in &self.tokens {
            if let (Some(column), Some(value)) = (self.columns.get(index), token_source.get(index))
            {
                expr = expr.and(equals(column, value));
            }
        }
        expr
    }

    /// Non-key columns to write: only the changed ones when original values are known.
    fn changed_columns(&self) -> Vec<(&'static str, sea_query::Value)> {
        self.columns
            .iter()
            .zip(self.values.iter())
            .enumerate()
            .filter(|(_, (column, _))| !self.key_columns.contains(column))
            .filter(|(index, (_, value))| match &self.original {
                Some(original) => original.get(*index) != Some(*value),
                None => true,
            })
            .map(|(_, (column, value))| (*column, value.clone()))
            .collect()
    }
}

impl<E: Entity> TrackedEntry for EntityEntry<E> {
    fn clone_box(&self) -> Box<dyn TrackedEntry> {
        Box::new(Self {
            table: self.table,
            key_columns: self.key_columns.clone(),
            key_values: self.key_values.clone(),
            columns: self.columns,
            values: self.values.clone(),
            original: self.original.clone(),
            tokens: self.tokens.clone(),
            state: self.state,
            _marker: PhantomData,
        })
    }

    fn accept(&mut self) {
        self.original = Some(self.values.clone());
        self.state = EntityState::Unchanged;
    }

    fn update_from(&mut self, other: Box<dyn TrackedEntry>) {
        if let Some(other) = other.as_any().downcast_ref::<Self>() {
            self.values = other.values.clone();
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn table(&self) -> &'static str {
        self.table
    }

    fn entity_type(&self) -> TypeId {
        TypeId::of::<E>()
    }

    fn columns(&self) -> &'static [&'static str] {
        self.columns
    }

    fn current_value(&self, column: &str) -> Option<&sea_query::Value> {
        let index = self.columns.iter().position(|c| *c == column)?;
        self.values.get(index)
    }

    fn set_current_value(
        &mut self,
        column: &str,
        value: sea_query::Value,
    ) -> std::result::Result<(), String> {
        let Some(index) = self.columns.iter().position(|c| *c == column) else {
            return Err(format!(
                "table '{}' has no mapped column '{column}'",
                self.table
            ));
        };
        if self.key_columns.contains(&column) {
            return Err(format!(
                "column '{column}' is part of the key of table '{}' and cannot be changed",
                self.table
            ));
        }
        match self.values.get_mut(index) {
            Some(slot) => {
                *slot = value;
                Ok(())
            }
            None => Err(format!(
                "the '{}' entry was removed by key and has no column values",
                self.table
            )),
        }
    }

    fn has_values(&self) -> bool {
        !self.values.is_empty()
    }

    fn state(&self) -> EntityState {
        self.state
    }

    fn set_state(&mut self, state: EntityState) {
        self.state = state;
    }

    fn build_statement(&self, backend: DbBackend, key_repr: &str) -> Option<PendingStatement> {
        let (sql, values) = match self.state {
            EntityState::Unchanged => return None,
            EntityState::Added => {
                let mut stmt = Query::insert();
                stmt.into_table(col(self.table))
                    .columns(self.columns.iter().map(|c| col(c)))
                    .values_panic(self.values.iter().cloned().map(SimpleExpr::from));
                backend.build_insert(&stmt)
            }
            EntityState::Modified => {
                let changed = self.changed_columns();
                if changed.is_empty() {
                    // Marked modified but nothing differs from the loaded values.
                    return None;
                }
                let mut stmt = Query::update();
                stmt.table(col(self.table));
                for (column, value) in changed {
                    stmt.value(col(column), value);
                }
                stmt.and_where(self.identity_where());
                backend.build_update(&stmt)
            }
            EntityState::Deleted => {
                let mut stmt = Query::delete();
                stmt.from_table(col(self.table))
                    .and_where(self.identity_where());
                backend.build_delete(&stmt)
            }
        };
        Some(PendingStatement {
            sql,
            values,
            state: self.state,
            table: self.table,
            key_repr: key_repr.to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EntryKey {
    type_id: TypeId,
    key_repr: String,
}

impl EntryKey {
    fn of<E: Entity>(key: &E::Key) -> Self {
        Self {
            type_id: TypeId::of::<E>(),
            key_repr: format!("{key:?}"),
        }
    }
}

pub(crate) struct ChangeTrackerSnapshot {
    order: Vec<EntryKey>,
    entries: HashMap<EntryKey, Box<dyn TrackedEntry>>,
}

/// Tracks entity state transitions (`Added`, `Unchanged`, `Modified`, `Deleted`)
/// within a [`DbContext`](struct@crate::DbContext) unit of work.
#[derive(Default)]
pub struct ChangeTracker {
    order: Vec<EntryKey>,
    entries: HashMap<EntryKey, Box<dyn TrackedEntry>>,
}

impl ChangeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_unchanged<E: Entity>(&mut self, entity: &E) {
        let entry_key = EntryKey::of::<E>(&entity.key());
        if !self.entries.contains_key(&entry_key) {
            self.order.push(entry_key.clone());
            self.entries.insert(
                entry_key,
                Box::new(EntityEntry::<E>::from_entity(
                    entity,
                    EntityState::Unchanged,
                )),
            );
        }
    }

    pub fn add<E: Entity>(&mut self, entity: &E) {
        let entry_key = EntryKey::of::<E>(&entity.key());
        if !self.entries.contains_key(&entry_key) {
            self.order.push(entry_key.clone());
        }
        self.entries.insert(
            entry_key,
            Box::new(EntityEntry::<E>::from_entity(entity, EntityState::Added)),
        );
    }

    /// Marks `entity` as `Modified` with its current values.
    ///
    /// For an entity loaded through a tracking query (or saved by this context), the original
    /// values are kept, so `save_changes` writes only the changed columns and skips the
    /// statement when nothing changed. An untracked entity is written in full.
    pub fn update<E: Entity>(&mut self, entity: &E) {
        let entry_key = EntryKey::of::<E>(&entity.key());
        let updated = Box::new(EntityEntry::<E>::from_entity(entity, EntityState::Modified));
        match self.entries.get_mut(&entry_key) {
            Some(existing) if existing.state() == EntityState::Added => {
                self.entries.insert(
                    entry_key,
                    Box::new(EntityEntry::<E>::from_entity(entity, EntityState::Added)),
                );
            }
            Some(existing) => {
                existing.update_from(updated);
                existing.set_state(EntityState::Modified);
            }
            None => {
                self.order.push(entry_key.clone());
                self.entries.insert(entry_key, updated);
            }
        }
    }

    /// Marks `entity` as `Deleted`. An untracked entity's concurrency tokens are checked
    /// against the values it carries.
    pub fn remove<E: Entity>(&mut self, entity: &E) {
        let entry_key = EntryKey::of::<E>(&entity.key());
        if self.entries.contains_key(&entry_key) {
            self.remove_by_key::<E>(&entity.key());
            return;
        }
        self.order.push(entry_key.clone());
        self.entries.insert(
            entry_key,
            Box::new(EntityEntry::<E>::from_entity(entity, EntityState::Deleted)),
        );
    }

    pub fn remove_by_key<E: Entity>(&mut self, key: &E::Key) {
        let entry_key = EntryKey::of::<E>(key);
        if let Some(existing) = self.entries.get_mut(&entry_key) {
            if existing.state() == EntityState::Added {
                self.entries.remove(&entry_key);
                self.order.retain(|k| k != &entry_key);
                return;
            }
            existing.set_state(EntityState::Deleted);
            return;
        }

        self.order.push(entry_key.clone());
        self.entries.insert(
            entry_key,
            Box::new(EntityEntry::<E> {
                table: E::TABLE_NAME,
                key_columns: E::key_columns(),
                key_values: E::key_values(key),
                columns: E::columns(),
                values: Vec::new(),
                original: None,
                // Only the key is known, so there is no token to check.
                tokens: Vec::new(),
                state: EntityState::Deleted,
                _marker: PhantomData,
            }),
        );
    }

    pub fn state_of<E: Entity>(&self, key: &E::Key) -> Option<EntityState> {
        let entry_key = EntryKey::of::<E>(key);
        self.entries.get(&entry_key).map(|e| e.state())
    }

    pub fn pending_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.state() != EntityState::Unchanged)
            .count()
    }

    pub fn tracked_count(&self) -> usize {
        self.entries.len()
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }

    pub(crate) fn snapshot(&self) -> ChangeTrackerSnapshot {
        let entries = self
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.clone_box()))
            .collect();
        ChangeTrackerSnapshot {
            order: self.order.clone(),
            entries,
        }
    }

    pub(crate) fn restore(&mut self, snapshot: ChangeTrackerSnapshot) {
        self.order = snapshot.order;
        self.entries = snapshot.entries;
    }

    pub(crate) fn pending_statements(&self, backend: DbBackend) -> Vec<PendingStatement> {
        self.order
            .iter()
            .filter_map(|key| {
                self.entries
                    .get(key)
                    .and_then(|entry| entry.build_statement(backend, &key.key_repr))
            })
            .collect()
    }

    pub(crate) fn pending_changes(&self) -> Vec<crate::interceptor::PendingChange> {
        self.order
            .iter()
            .filter_map(|key| {
                let entry = self.entries.get(key)?;
                (entry.state() != EntityState::Unchanged).then(|| {
                    crate::interceptor::PendingChange {
                        table: entry.table(),
                        state: entry.state(),
                        key: key.key_repr.clone(),
                    }
                })
            })
            .collect()
    }

    /// Calls `visit` for every pending (`Added`, `Modified`, `Deleted`) entry in save order.
    pub(crate) fn for_each_pending<F>(&mut self, mut visit: F) -> crate::error::Result<()>
    where
        F: FnMut(&mut dyn TrackedEntry, &str) -> crate::error::Result<()>,
    {
        for key in &self.order {
            if let Some(entry) = self.entries.get_mut(key)
                && entry.state() != EntityState::Unchanged
            {
                visit(entry.as_mut(), &key.key_repr)?;
            }
        }
        Ok(())
    }

    pub(crate) fn accept_all_changes(&mut self) {
        let mut retained = Vec::with_capacity(self.order.len());
        for key in self.order.drain(..) {
            if let Some(entry) = self.entries.get_mut(&key) {
                if entry.state() == EntityState::Deleted {
                    self.entries.remove(&key);
                } else {
                    entry.accept();
                    retained.push(key);
                }
            }
        }
        self.order = retained;
    }
}

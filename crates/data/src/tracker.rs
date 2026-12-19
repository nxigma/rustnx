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
    fn build_statement(&self, backend: DbBackend, key_repr: &str) -> Option<PendingStatement>;
}

struct EntityEntry<E: Entity> {
    table: &'static str,
    key_columns: Vec<&'static str>,
    key_values: Vec<sea_query::Value>,
    columns: &'static [&'static str],
    values: Vec<sea_query::Value>,
    state: EntityState,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> EntityEntry<E> {
    fn from_entity(entity: &E, state: EntityState) -> Self {
        Self {
            table: E::TABLE_NAME,
            key_columns: E::key_columns(),
            key_values: E::key_values(&entity.key()),
            columns: E::columns(),
            values: entity.to_values(),
            state,
            _marker: PhantomData,
        }
    }

    fn key_where(&self) -> SimpleExpr {
        let mut key = self.key_columns.iter().zip(self.key_values.iter());
        let (column, value) = key
            .next()
            .expect("entity must have at least one key column");
        let mut expr = Expr::col(col(column)).eq(value.clone());
        for (column, value) in key {
            expr = expr.and(Expr::col(col(column)).eq(value.clone()));
        }
        expr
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
            state: self.state,
            _marker: PhantomData,
        })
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
                let mut stmt = Query::update();
                stmt.table(col(self.table));
                for (column, value) in self.columns.iter().zip(self.values.iter()) {
                    if !self.key_columns.contains(column) {
                        stmt.value(col(column), value.clone());
                    }
                }
                stmt.and_where(self.key_where());
                backend.build_update(&stmt)
            }
            EntityState::Deleted => {
                let mut stmt = Query::delete();
                stmt.from_table(col(self.table)).and_where(self.key_where());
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

    pub fn update<E: Entity>(&mut self, entity: &E) {
        let entry_key = EntryKey::of::<E>(&entity.key());
        let next_state = match self.entries.get(&entry_key) {
            Some(existing) if existing.state() == EntityState::Added => EntityState::Added,
            Some(_) => EntityState::Modified,
            None => {
                self.order.push(entry_key.clone());
                EntityState::Modified
            }
        };
        self.entries.insert(
            entry_key,
            Box::new(EntityEntry::<E>::from_entity(entity, next_state)),
        );
    }

    pub fn remove<E: Entity>(&mut self, entity: &E) {
        self.remove_by_key::<E>(&entity.key());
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

    pub(crate) fn accept_all_changes(&mut self) {
        let mut retained = Vec::with_capacity(self.order.len());
        for key in self.order.drain(..) {
            if let Some(entry) = self.entries.get_mut(&key) {
                if entry.state() == EntityState::Deleted {
                    self.entries.remove(&key);
                } else {
                    entry.set_state(EntityState::Unchanged);
                    retained.push(key);
                }
            }
        }
        self.order = retained;
    }
}

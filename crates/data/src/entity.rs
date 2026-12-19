use std::fmt::Debug;
use std::hash::Hash;

use sea_query::{Alias, Value};
use sqlx::any::AnyRow;

use crate::error::Result;
use crate::model::{ColumnMetadata, EntityMetadata, KeyMetadata};

/// Maps a Rust struct to a relational database table for `DbSet<E>` and `ChangeTracker`.
pub trait Entity: Clone + Send + Sync + 'static {
    /// Primary key type.
    type Key: Clone + Send + Sync + Debug + Eq + Hash + 'static;

    /// Database table name.
    const TABLE_NAME: &'static str;

    /// Primary key column name.
    const KEY_COLUMN: &'static str;

    /// Returns the entity's primary key value.
    fn key(&self) -> Self::Key;

    /// Converts a key into a single `sea_query::Value`.
    ///
    /// Composite keys use [`Entity::key_values`]; this method panics when called
    /// with a composite key.
    fn key_value(key: &Self::Key) -> Value {
        let values = Self::key_values(key);
        if values.len() == 1 {
            return values.into_iter().next().expect("one key value");
        }
        panic!(
            "entity '{}' has a composite key; use Entity::key_values() instead of Entity::key_value()",
            Self::TABLE_NAME
        )
    }

    /// Converts a key into ordered `sea_query::Value`s matching [`Entity::key_columns`].
    fn key_values(key: &Self::Key) -> Vec<Value> {
        vec![Self::key_value(key)]
    }

    /// Ordered primary key column names matching [`Entity::key_values`].
    fn key_columns() -> Vec<&'static str> {
        vec![Self::KEY_COLUMN]
    }

    /// Ordered list of all mapped columns (including the primary key).
    fn columns() -> &'static [&'static str];

    /// Returns model metadata for this entity.
    ///
    /// Hand-written implementations get a basic description from `TABLE_NAME`,
    /// `columns()`, and the primary key methods. `#[derive(Entity)]` provides
    /// full metadata generated from the struct fields and attributes.
    fn metadata() -> EntityMetadata {
        EntityMetadata {
            table: Self::TABLE_NAME,
            columns: Self::columns()
                .iter()
                .map(|name| ColumnMetadata::new(name, ""))
                .collect(),
            key: KeyMetadata {
                columns: Self::key_columns(),
            },
            indexes: Vec::new(),
            relations: Vec::new(),
        }
    }

    /// Ordered column values matching [`Entity::columns`].
    fn to_values(&self) -> Vec<sea_query::Value>;

    /// Hydrates an entity from a `sqlx::any::AnyRow`.
    fn from_row(row: &AnyRow) -> Result<Self>;
}

/// Helper to create a `sea_query::Alias` for a column or table identifier.
pub fn col(name: &str) -> Alias {
    Alias::new(name)
}

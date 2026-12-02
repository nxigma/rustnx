use std::fmt::Debug;
use std::hash::Hash;

use sea_query::Alias;
use sqlx::any::AnyRow;

use crate::error::Result;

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

    /// Converts a key into a `sea_query::Value`.
    fn key_value(key: &Self::Key) -> sea_query::Value;

    /// Ordered list of all mapped columns (including the primary key).
    fn columns() -> &'static [&'static str];

    /// Ordered column values matching [`Entity::columns`].
    fn to_values(&self) -> Vec<sea_query::Value>;

    /// Hydrates an entity from a `sqlx::any::AnyRow`.
    fn from_row(row: &AnyRow) -> Result<Self>;
}

/// Helper to create a `sea_query::Alias` for a column or table identifier.
pub fn col(name: &str) -> Alias {
    Alias::new(name)
}

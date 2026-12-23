//! Eager loading of navigations with split queries (`DbQuery::include` / `include_with`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use sea_query::{Expr, Value};

use crate::column::ColumnExpr;
use crate::context::DbContext;
use crate::entity::{Entity, col};
use crate::error::{DataError, Result};
use crate::model::Navigation;
use crate::query::DbQuery;

/// Join values per `IN (...)` query; below every backend's parameter limit.
pub(crate) const INCLUDE_CHUNK_SIZE: usize = 1000;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Settings the root query passes to every included navigation when it runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LoadOptions {
    pub(crate) tracking: bool,
    pub(crate) apply_query_filters: bool,
}

/// Loads one navigation of `E` into a batch of parents.
pub(crate) trait IncludeLoader<E: Entity>: Send + Sync {
    fn load<'a>(
        &'a self,
        context: &'a DbContext,
        parents: &'a mut [E],
        options: LoadOptions,
    ) -> BoxFuture<'a, Result<()>>;
}

/// An included navigation and the query that loads it (filters, ordering, and nested
/// includes from `include_with`).
pub(crate) struct NavigationInclude<E: Entity, T: Entity> {
    pub(crate) navigation: Navigation<E, T>,
    pub(crate) query: DbQuery<T>,
}

impl<E: Entity, T: Entity> IncludeLoader<E> for NavigationInclude<E, T> {
    fn load<'a>(
        &'a self,
        context: &'a DbContext,
        parents: &'a mut [E],
        options: LoadOptions,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // Configuration errors surface even when the root query returned no rows.
            let name = self.navigation.name();
            let set = self.navigation.setter().ok_or_else(|| {
                DataError::InvalidEntity(format!(
                    "navigation '{name}' on entity '{}' cannot be loaded: it was created with \
                     Navigation::new; use Navigation::with_setter or #[derive(Entity)]",
                    E::TABLE_NAME
                ))
            })?;
            let model = context.model().ok_or_else(|| {
                DataError::InvalidEntity(format!(
                    "include('{name}') needs the context's model; use a #[derive(DbContext)] \
                     context or DbContext::with_model"
                ))
            })?;
            let relation = model.relation::<E>(name)?;
            let owner_index = column_index::<E>(relation.owner_column)?;
            let target_index = column_index::<T>(relation.target_column)?;
            if parents.is_empty() {
                // Validate nested includes too.
                return self.query.load_includes(&mut []).await;
            }

            // The join value of every parent, and the distinct values to load.
            let mut parent_keys = Vec::with_capacity(parents.len());
            let mut distinct = Vec::new();
            let mut parents_per_key: HashMap<ValueKey, usize> = HashMap::new();
            for parent in parents.iter() {
                let value = parent.to_values().swap_remove(owner_index);
                let key = ValueKey::of(&value);
                if let Some(key) = &key {
                    let count = parents_per_key.entry(key.clone()).or_insert(0);
                    if *count == 0 {
                        distinct.push(value);
                    }
                    *count += 1;
                }
                parent_keys.push(key);
            }

            if distinct.is_empty() {
                self.query.load_includes(&mut []).await?;
            }
            let mut children: HashMap<ValueKey, Vec<T>> = HashMap::new();
            for chunk in distinct.chunks(INCLUDE_CHUNK_SIZE) {
                let mut query = self.query.clone();
                query.set_tracking(options.tracking);
                if !options.apply_query_filters {
                    query = query.ignore_query_filters();
                }
                let in_chunk = Expr::col(col(relation.target_column)).is_in(chunk.iter().cloned());
                for child in query
                    .filter(ColumnExpr::<T>::from(in_chunk))
                    .to_list()
                    .await?
                {
                    let value = child.to_values().swap_remove(target_index);
                    if let Some(key) = ValueKey::of(&value) {
                        children.entry(key).or_default().push(child);
                    }
                }
            }

            for (parent, key) in parents.iter_mut().zip(parent_keys) {
                let loaded = match key {
                    Some(key) => {
                        let remaining = parents_per_key.get_mut(&key).map(|count| {
                            *count -= 1;
                            *count
                        });
                        // The last parent with this key takes the entities; earlier ones clone.
                        if remaining == Some(0) {
                            children.remove(&key).unwrap_or_default()
                        } else {
                            children.get(&key).cloned().unwrap_or_default()
                        }
                    }
                    None => Vec::new(),
                };
                set(parent, loaded);
            }
            Ok(())
        })
    }
}

fn column_index<E: Entity>(column: &str) -> Result<usize> {
    E::columns()
        .iter()
        .position(|candidate| *candidate == column)
        .ok_or_else(|| {
            DataError::InvalidEntity(format!(
                "column '{column}' is not mapped on entity table '{}'",
                E::TABLE_NAME
            ))
        })
}

/// A join value normalized for matching: integers of every width compare equal, so an
/// `INTEGER` foreign key matches a `BIGINT` key. `NULL` has no key and matches nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ValueKey {
    Int(i128),
    Text(String),
    Bytes(Vec<u8>),
    Other(String),
}

impl ValueKey {
    pub(crate) fn of(value: &Value) -> Option<Self> {
        Some(match value {
            Value::Bool(v) => Self::Int(i128::from((*v)?)),
            Value::TinyInt(v) => Self::Int(i128::from((*v)?)),
            Value::SmallInt(v) => Self::Int(i128::from((*v)?)),
            Value::Int(v) => Self::Int(i128::from((*v)?)),
            Value::BigInt(v) => Self::Int(i128::from((*v)?)),
            Value::TinyUnsigned(v) => Self::Int(i128::from((*v)?)),
            Value::SmallUnsigned(v) => Self::Int(i128::from((*v)?)),
            Value::Unsigned(v) => Self::Int(i128::from((*v)?)),
            Value::BigUnsigned(v) => Self::Int(i128::from((*v)?)),
            Value::String(v) => Self::Text(v.as_deref()?.clone()),
            Value::Char(v) => Self::Text((*v)?.to_string()),
            Value::Bytes(v) => Self::Bytes(v.as_deref()?.clone()),
            other => {
                let rendered = format!("{other:?}");
                // `Variant(None)` is `NULL` for every remaining value type.
                if rendered.ends_with("(None)") {
                    return None;
                }
                Self::Other(rendered)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_widths_match_and_null_has_no_key() {
        assert_eq!(
            ValueKey::of(&Value::Int(Some(7))),
            ValueKey::of(&Value::BigInt(Some(7)))
        );
        assert_eq!(ValueKey::of(&Value::BigInt(None)), None);
        assert_eq!(ValueKey::of(&Value::String(None)), None);
        assert_ne!(
            ValueKey::of(&Value::String(Some(Box::new("7".into())))),
            ValueKey::of(&Value::Int(Some(7)))
        );
    }
}

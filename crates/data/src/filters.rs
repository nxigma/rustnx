//! Global query filters (EF Core `HasQueryFilter`) and the request-scoped values they read.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use sea_query::SimpleExpr;

use crate::column::ColumnExpr;
use crate::entity::Entity;
use crate::error::{DataError, Result};

type SharedValue = Arc<dyn Any + Send + Sync>;
type FilterFn = Arc<dyn Fn(&FilterContext) -> Result<SimpleExpr> + Send + Sync>;

/// Values a global query filter can read, such as the current tenant.
///
/// Values are set on a context with [`DbContext::set_filter_value`](struct@crate::DbContext),
/// usually once per request (contexts registered with `add_db_context` are scoped).
#[derive(Clone, Default)]
pub struct FilterContext {
    values: HashMap<TypeId, SharedValue>,
}

impl FilterContext {
    /// Returns the value of type `T`, if one was set.
    pub fn get<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.values
            .get(&TypeId::of::<T>())
            .and_then(|value| value.downcast_ref::<T>())
    }

    /// Returns the value of type `T`, or an error when it was not set.
    ///
    /// Use it in filters that must not run without the value (a tenant filter, for example):
    /// the query then fails instead of returning every tenant's rows.
    pub fn require<T: Any + Send + Sync>(&self) -> Result<&T> {
        self.get::<T>().ok_or_else(|| {
            DataError::InvalidEntity(format!(
                "global query filter needs a `{}` value; call DbContext::set_filter_value first",
                type_name::<T>()
            ))
        })
    }
}

impl fmt::Debug for FilterContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilterContext")
            .field("values", &self.values.len())
            .finish()
    }
}

/// Filter values stored on a context and shared by its clones.
#[derive(Default)]
pub(crate) struct FilterValues {
    values: Mutex<HashMap<TypeId, SharedValue>>,
}

impl FilterValues {
    pub(crate) fn set<T: Any + Send + Sync>(&self, value: T) {
        self.lock().insert(TypeId::of::<T>(), Arc::new(value));
    }

    pub(crate) fn snapshot(&self) -> FilterContext {
        FilterContext {
            values: self.lock().clone(),
        }
    }

    pub(crate) fn copy_from(&self, other: &FilterValues) {
        let values = other.lock().clone();
        *self.lock() = values;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<TypeId, SharedValue>> {
        self.values.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Global query filters of a model, keyed by entity type.
#[derive(Clone, Default)]
pub(crate) struct QueryFilters {
    filters: HashMap<TypeId, Vec<FilterFn>>,
}

impl QueryFilters {
    pub(crate) fn add<E, F>(&mut self, filter: F)
    where
        E: Entity,
        F: Fn(&FilterContext) -> Result<ColumnExpr<E>> + Send + Sync + 'static,
    {
        let erased: FilterFn = Arc::new(move |ctx| filter(ctx).map(ColumnExpr::into_simple_expr));
        self.filters
            .entry(TypeId::of::<E>())
            .or_default()
            .push(erased);
    }

    pub(crate) fn has_filters<E: Entity>(&self) -> bool {
        self.filters.contains_key(&TypeId::of::<E>())
    }

    /// Evaluates the filters for `E` in registration order.
    pub(crate) fn evaluate<E: Entity>(&self, ctx: &FilterContext) -> Result<Vec<SimpleExpr>> {
        self.filters
            .get(&TypeId::of::<E>())
            .map(|filters| filters.iter().map(|filter| filter(ctx)).collect())
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    pub(crate) fn entity_count(&self) -> usize {
        self.filters.len()
    }
}

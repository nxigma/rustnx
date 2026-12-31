//! Navigation expressions (`Order::CUSTOMER.then(Customer::NAME)`, `Customer::ORDERS.count()`,
//! `.any_where(..)`), rendered as correlated subqueries resolved against the model when the
//! query runs.

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_query::{Alias, Expr, ExprTrait, Func, Query, SelectStatement, SimpleExpr};

use crate::backend::DbBackend;
use crate::column::{AggregateExpr, Column, ColumnExpr, Numeric, avg_for, sum_for};
use crate::entity::{Entity, col};
use crate::error::{DataError, Result};
use crate::filters::FilterContext;
use crate::model::{Navigation, RelationKind};
use crate::model_builder::ModelMetadata;
use crate::value::{ColumnInput, DbValue};

/// Deepest nesting of navigation subqueries, which also stops global filters that reach
/// each other through navigations from recursing forever.
const MAX_DEPTH: usize = 16;

type ResolveFn = dyn Fn(&Scope<'_>) -> Result<SimpleExpr> + Send + Sync;

/// A SQL expression, either built already or resolved when the query runs.
#[doc(hidden)]
#[derive(Clone)]
pub struct ExprNode(Inner);

#[derive(Clone)]
enum Inner {
    Ready(SimpleExpr),
    /// Resolved when the query runs; `fallback` is the backend-neutral form returned by
    /// `into_simple_expr`, when there is one.
    Deferred {
        resolve: Arc<ResolveFn>,
        fallback: Option<SimpleExpr>,
    },
}

impl fmt::Debug for ExprNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Inner::Ready(expr) => f.debug_tuple("Ready").field(expr).finish(),
            Inner::Deferred { .. } => f.write_str("Deferred(..)"),
        }
    }
}

impl ExprNode {
    pub(crate) fn ready(expr: impl Into<SimpleExpr>) -> Self {
        Self(Inner::Ready(expr.into()))
    }

    pub(crate) fn deferred(
        resolve: impl Fn(&Scope<'_>) -> Result<SimpleExpr> + Send + Sync + 'static,
    ) -> Self {
        Self(Inner::Deferred {
            resolve: Arc::new(resolve),
            fallback: None,
        })
    }

    /// An expression that depends on the backend; `fallback` is its backend-neutral form.
    pub(crate) fn per_backend(
        fallback: SimpleExpr,
        resolve: impl Fn(DbBackend) -> SimpleExpr + Send + Sync + 'static,
    ) -> Self {
        Self(Inner::Deferred {
            resolve: Arc::new(move |scope| Ok(resolve(scope.backend))),
            fallback: Some(fallback),
        })
    }

    /// An expression only PostgreSQL supports; other backends fail when the query is built.
    #[cfg(feature = "postgres")]
    pub(crate) fn postgres_only(feature: &'static str, expr: SimpleExpr) -> Self {
        let fallback = Some(expr.clone());
        Self(Inner::Deferred {
            resolve: Arc::new(move |scope| match scope.backend {
                DbBackend::Postgres => Ok(expr.clone()),
                backend => Err(DataError::UnsupportedBackend { backend, feature }),
            }),
            fallback,
        })
    }

    pub(crate) fn resolve(&self, scope: &Scope<'_>) -> Result<SimpleExpr> {
        match &self.0 {
            Inner::Ready(expr) => Ok(expr.clone()),
            Inner::Deferred { resolve, .. } => resolve(scope),
        }
    }

    /// The expression, when it needs no model.
    pub(crate) fn into_ready(self) -> Option<SimpleExpr> {
        match self.0 {
            Inner::Ready(expr) => Some(expr),
            Inner::Deferred { fallback, .. } => fallback,
        }
    }

    pub(crate) fn expect_ready(self, what: &str) -> SimpleExpr {
        self.into_ready().unwrap_or_else(|| {
            panic!(
                "{what} uses a navigation, which is resolved against the model when the query \
                 runs; pass it to a query instead of converting it to a sea_query expression"
            )
        })
    }

    pub(crate) fn map(self, f: impl Fn(SimpleExpr) -> SimpleExpr + Send + Sync + 'static) -> Self {
        match self.0 {
            Inner::Ready(expr) => Self::ready(f(expr)),
            Inner::Deferred { resolve, fallback } => {
                let f = Arc::new(f);
                let fallback = fallback.map(|expr| f(expr));
                Self(Inner::Deferred {
                    resolve: Arc::new(move |scope| resolve(scope).map(|expr| f(expr))),
                    fallback,
                })
            }
        }
    }

    /// One expression built from several, resolved together.
    pub(crate) fn combine(
        nodes: Vec<Self>,
        f: impl Fn(Vec<SimpleExpr>) -> SimpleExpr + Send + Sync + 'static,
    ) -> Self {
        let ready: Option<Vec<_>> = nodes.iter().cloned().map(Self::into_ready).collect();
        let fallback = ready.map(&f);
        if nodes.iter().all(|node| matches!(node.0, Inner::Ready(_)))
            && let Some(expr) = fallback
        {
            return Self::ready(expr);
        }
        Self(Inner::Deferred {
            resolve: Arc::new(move |scope| {
                let exprs: Result<Vec<_>> = nodes.iter().map(|node| node.resolve(scope)).collect();
                Ok(f(exprs?))
            }),
            fallback,
        })
    }

    pub(crate) fn zip(
        self,
        other: Self,
        f: impl Fn(SimpleExpr, SimpleExpr) -> SimpleExpr + Send + Sync + 'static,
    ) -> Self {
        match (self.0, other.0) {
            (Inner::Ready(left), Inner::Ready(right)) => Self::ready(f(left, right)),
            (left, right) => {
                let (left, right) = (Self(left), Self(right));
                let f = Arc::new(f);
                let fallback = left
                    .clone()
                    .into_ready()
                    .zip(right.clone().into_ready())
                    .map(|(l, r)| f(l, r));
                Self(Inner::Deferred {
                    resolve: Arc::new(move |scope| {
                        Ok(f(left.resolve(scope)?, right.resolve(scope)?))
                    }),
                    fallback,
                })
            }
        }
    }
}

/// What a deferred expression resolves against: the model, the filter values, and the
/// alias of the entity the expression belongs to.
pub(crate) struct Scope<'a> {
    backend: DbBackend,
    model: Option<&'a ModelMetadata>,
    filter_values: &'a FilterContext,
    apply_query_filters: bool,
    /// Alias of the current entity's table; `None` for the root (its table name).
    outer: Option<String>,
    aliases: &'a Cell<usize>,
    depth: usize,
}

impl<'a> Scope<'a> {
    pub(crate) fn root(
        backend: DbBackend,
        model: Option<&'a ModelMetadata>,
        filter_values: &'a FilterContext,
        apply_query_filters: bool,
        aliases: &'a Cell<usize>,
    ) -> Self {
        Self {
            backend,
            model,
            filter_values,
            apply_query_filters,
            outer: None,
            aliases,
            depth: 0,
        }
    }

    fn child(&self, alias: String) -> Self {
        Self {
            backend: self.backend,
            model: self.model,
            filter_values: self.filter_values,
            apply_query_filters: self.apply_query_filters,
            outer: Some(alias),
            aliases: self.aliases,
            depth: self.depth + 1,
        }
    }

    /// The model's global query filters for `E`, resolved in this scope.
    pub(crate) fn global_filters<E: Entity>(&self) -> Result<Vec<SimpleExpr>> {
        let Some(model) = self.model.filter(|_| self.apply_query_filters) else {
            return Ok(Vec::new());
        };
        let filters = model.query_filters();
        if !filters.has_filters::<E>() {
            return Ok(Vec::new());
        }
        filters
            .evaluate::<E>(self.filter_values)?
            .iter()
            .map(|filter| filter.resolve(self))
            .collect()
    }
}

/// `SELECT ... FROM <target> AS rnxN WHERE rnxN.<target column> = <outer>.<owner column>`,
/// with the target's global query filters; `build` adds the selection and predicates.
fn correlated<E: Entity, T: Entity>(
    scope: &Scope<'_>,
    navigation: &'static str,
    method: &str,
    build: impl FnOnce(&mut SelectStatement, &Alias, &Scope<'_>) -> Result<()>,
) -> Result<SimpleExpr> {
    Ok(SimpleExpr::SubQuery(
        None,
        Box::new(
            correlated_select::<E, T>(scope, navigation, method, None, build)?
                .into_sub_query_statement(),
        ),
    ))
}

fn correlated_select<E: Entity, T: Entity>(
    scope: &Scope<'_>,
    navigation: &'static str,
    method: &str,
    required_kind: Option<RelationKind>,
    build: impl FnOnce(&mut SelectStatement, &Alias, &Scope<'_>) -> Result<()>,
) -> Result<SelectStatement> {
    let error = |message: String| DataError::InvalidEntity(message);
    if scope.depth >= MAX_DEPTH {
        return Err(error(format!(
            "{method}('{navigation}') nests navigations more than {MAX_DEPTH} levels deep; \
             check global query filters that reach each other through navigations"
        )));
    }
    let model = scope.model.ok_or_else(|| {
        error(format!(
            "{method}('{navigation}') needs the context's model; use a #[derive(DbContext)] \
             context or DbContext::with_model"
        ))
    })?;
    let relation = model.relation::<E>(navigation)?;
    if let Some(kind) = required_kind
        && relation.kind != kind
    {
        return Err(error(format!(
            "{method}() needs a reference navigation, but '{navigation}' on entity '{}' is a \
             collection; use any_where, count, sum, min, or max",
            E::TABLE_NAME
        )));
    }
    let number = scope.aliases.get() + 1;
    scope.aliases.set(number);
    let alias = format!("rnx{number}");
    let outer = scope
        .outer
        .clone()
        .unwrap_or_else(|| E::TABLE_NAME.to_string());

    let mut select = Query::select();
    select.from_as(col(T::TABLE_NAME), col(&alias));
    select.and_where(
        Expr::col((col(&alias), col(relation.target_column)))
            .equals((col(&outer), col(relation.owner_column))),
    );
    let inner = scope.child(alias.clone());
    for filter in inner.global_filters::<T>()? {
        select.and_where(filter);
    }
    build(&mut select, &col(&alias), &inner)?;
    Ok(select)
}

/// A value of a related entity reached through a reference navigation
/// (`Order::CUSTOMER.then(Customer::NAME)`), `NULL` when there is no related row.
///
/// Use it in `filter`, `select`, and ordering like a column of `E`.
pub struct NavigationValue<E: Entity, T> {
    node: ExprNode,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E: Entity, T> Clone for NavigationValue<E, T> {
    fn clone(&self) -> Self {
        Self {
            node: self.node.clone(),
            _marker: PhantomData,
        }
    }
}

impl<E: Entity, T> fmt::Debug for NavigationValue<E, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NavigationValue").field(&self.node).finish()
    }
}

impl<E: Entity, T> NavigationValue<E, T> {
    pub(crate) fn node(&self) -> ExprNode {
        self.node.clone()
    }

    fn compare(
        self,
        f: impl Fn(SimpleExpr) -> SimpleExpr + Send + Sync + 'static,
    ) -> ColumnExpr<E> {
        ColumnExpr::from_node(self.node.map(f))
    }

    /// Builds `value IS NULL`: true when there is no related row, or its value is `NULL`.
    pub fn is_null(self) -> ColumnExpr<E> {
        self.compare(|expr| expr.is_null())
    }

    /// Builds `value IS NOT NULL`.
    pub fn is_not_null(self) -> ColumnExpr<E> {
        self.compare(|expr| expr.is_not_null())
    }
}

macro_rules! comparisons {
    ($($name:ident => $op:ident, $doc:literal;)+) => {
        impl<E: Entity, T: ColumnInput> NavigationValue<E, T> {
            $(
                #[doc = $doc]
                pub fn $name(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
                    let value = T::input_to_value(value.into());
                    self.compare(move |expr| ExprTrait::$op(expr, value.clone()))
                }
            )+
        }
    };
}

comparisons! {
    eq => eq, "Builds `value = input`.";
    ne => ne, "Builds `value <> input`.";
    gt => gt, "Builds `value > input`.";
    ge => gte, "Builds `value >= input`.";
    lt => lt, "Builds `value < input`.";
    le => lte, "Builds `value <= input`.";
}

impl<E: Entity, T: Entity> Navigation<E, T> {
    /// A column of the related entity of a reference navigation (LINQ `o.Customer.Name`):
    /// `(SELECT name FROM customers ... LIMIT 1)`.
    ///
    /// Collections fail when the query runs; use [`Navigation::any_where`] or an aggregate.
    pub fn then<V: DbValue>(self, column: Column<T, V>) -> NavigationValue<E, V> {
        let name = self.name();
        let column = column.name();
        NavigationValue {
            node: ExprNode::deferred(move |scope| {
                let select = correlated_select::<E, T>(
                    scope,
                    name,
                    "then",
                    Some(RelationKind::HasOne),
                    |select, alias, _| {
                        select.expr(Expr::col((alias.clone(), col(column))));
                        select.limit(1);
                        Ok(())
                    },
                )?;
                Ok(SimpleExpr::SubQuery(
                    None,
                    Box::new(select.into_sub_query_statement()),
                ))
            }),
            _marker: PhantomData,
        }
    }

    /// The number of related rows (LINQ `c.Orders.Count()`).
    pub fn count(self) -> AggregateExpr<E, i64> {
        self.aggregate("count", |_, _| Expr::col(sea_query::Asterisk).count())
    }

    /// The number of related rows matching `predicate` (LINQ `c.Orders.Count(pred)`).
    pub fn count_where(self, predicate: ColumnExpr<T>) -> AggregateExpr<E, i64> {
        let name = self.name();
        let predicate = predicate.into_node();
        AggregateExpr::from_node(ExprNode::deferred(move |scope| {
            correlated::<E, T>(scope, name, "count_where", |select, _, inner| {
                select.expr(Expr::col(sea_query::Asterisk).count());
                select.and_where(predicate.resolve(inner)?);
                Ok(())
            })
        }))
    }

    /// The sum of a related column, `0` when there are no related rows (LINQ `Sum`).
    pub fn sum<V: DbValue + Numeric>(self, column: Column<T, V>) -> AggregateExpr<E, V> {
        let column = column.name();
        self.aggregate("sum", move |alias, scope| {
            sum_for::<V>(
                Func::coalesce([
                    Func::sum(Expr::col((alias.clone(), col(column)))).into(),
                    Expr::val(0).into(),
                ])
                .into(),
                scope.backend,
            )
        })
    }

    /// The average of a related column, `NULL` when there are no related rows.
    pub fn avg<V: DbValue + Numeric>(self, column: Column<T, V>) -> AggregateExpr<E, f64> {
        let column = column.name();
        self.aggregate("avg", move |alias, scope| {
            avg_for(
                Func::avg(Expr::col((alias.clone(), col(column)))).into(),
                scope.backend,
            )
        })
    }

    /// The smallest value of a related column, `NULL` when there are no related rows.
    pub fn min<V: DbValue>(self, column: Column<T, V>) -> AggregateExpr<E, V> {
        let column = column.name();
        self.aggregate("min", move |alias, _| {
            Func::min(Expr::col((alias.clone(), col(column)))).into()
        })
    }

    /// The largest value of a related column, `NULL` when there are no related rows.
    pub fn max<V: DbValue>(self, column: Column<T, V>) -> AggregateExpr<E, V> {
        let column = column.name();
        self.aggregate("max", move |alias, _| {
            Func::max(Expr::col((alias.clone(), col(column)))).into()
        })
    }

    /// True when at least one related row exists (LINQ `c.Orders.Any()`).
    pub fn any(self) -> ColumnExpr<E> {
        self.exists("any", None, false)
    }

    /// True when at least one related row matches `predicate` (LINQ `Any(pred)`).
    pub fn any_where(self, predicate: ColumnExpr<T>) -> ColumnExpr<E> {
        self.exists("any_where", Some(predicate.into_node()), false)
    }

    /// True when every related row matches `predicate`, including when there are none
    /// (LINQ `All(pred)`): `NOT EXISTS (... AND NOT predicate)`.
    pub fn all(self, predicate: ColumnExpr<T>) -> ColumnExpr<E> {
        self.exists("all", Some(predicate.into_node()), true)
    }

    fn aggregate<V>(
        self,
        method: &'static str,
        selection: impl Fn(&Alias, &Scope<'_>) -> SimpleExpr + Send + Sync + 'static,
    ) -> AggregateExpr<E, V> {
        let name = self.name();
        AggregateExpr::from_node(ExprNode::deferred(move |scope| {
            correlated::<E, T>(scope, name, method, |select, alias, inner| {
                select.expr(selection(alias, inner));
                Ok(())
            })
        }))
    }

    fn exists(
        self,
        method: &'static str,
        predicate: Option<ExprNode>,
        negate: bool,
    ) -> ColumnExpr<E> {
        let name = self.name();
        ColumnExpr::from_node(ExprNode::deferred(move |scope| {
            let select =
                correlated_select::<E, T>(scope, name, method, None, |select, _, inner| {
                    select.expr(Expr::val(1));
                    if let Some(predicate) = &predicate {
                        let predicate = predicate.resolve(inner)?;
                        select.and_where(if negate { predicate.not() } else { predicate });
                    }
                    Ok(())
                })?;
            let exists = Expr::exists(select);
            Ok(if negate { exists.not() } else { exists })
        }))
    }
}

/// A key `order_by` / `then_by` accept: a column, an aggregate, or a navigation value.
pub trait OrderKey<E: Entity> {
    #[doc(hidden)]
    fn order_node(self) -> std::result::Result<ExprNode, String>;
}

impl<E: Entity, T: DbValue> OrderKey<E> for Column<E, T> {
    fn order_node(self) -> std::result::Result<ExprNode, String> {
        let name = self.name();
        if E::columns().contains(&name) {
            Ok(ExprNode::ready(Expr::col(col(name))))
        } else {
            Err(format!(
                "column '{name}' is not mapped on entity table '{}'",
                E::TABLE_NAME
            ))
        }
    }
}

impl<E: Entity, T> OrderKey<E> for AggregateExpr<E, T> {
    fn order_node(self) -> std::result::Result<ExprNode, String> {
        Ok(self.node())
    }
}

impl<E: Entity, T> OrderKey<E> for NavigationValue<E, T> {
    fn order_node(self) -> std::result::Result<ExprNode, String> {
        Ok(self.node)
    }
}

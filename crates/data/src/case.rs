//! Conditional expressions: `case().when(predicate, value).otherwise(value)`.

use std::marker::PhantomData;

use sea_query::{CaseStatement, SimpleExpr};

use crate::column::{AggregateExpr, ColumnExpr, cast_operand, custom_store_type};
use crate::entity::Entity;
use crate::navigation::ExprNode;
use crate::value::DbValue;

/// Starts a `CASE WHEN ... THEN ... ELSE ... END` expression.
///
/// The first matching branch wins. The result works wherever an aggregate does: in
/// `select`, `having`, and ordering, and compared with a value in `filter`.
///
/// ```ignore
/// let condition = case()
///     .when(Stock::AVAILABLE.sum().le(0), 2)
///     .when(Stock::AVAILABLE.sum().le_expr(Stock::MIN_STOCK.min()), 1)
///     .otherwise(0);
/// ```
///
/// Every value has the type of the first one, which is also the type to select it as (`i32`
/// above). Use `Some(..)` and `None` for a nullable result. Values are bound parameters.
pub fn case() -> Case {
    Case { _private: () }
}

/// A `CASE` without branches; created by [`case`].
#[derive(Debug, Clone, Copy)]
pub struct Case {
    _private: (),
}

impl Case {
    /// Adds the first `WHEN predicate THEN value`.
    pub fn when<E: Entity, T: DbValue>(
        self,
        predicate: impl Into<ColumnExpr<E>>,
        value: T,
    ) -> CaseWhen<E, T> {
        CaseWhen {
            nodes: Vec::new(),
            _marker: PhantomData,
        }
        .when(predicate, value)
    }
}

/// A `CASE` with at least one branch; finish it with [`CaseWhen::otherwise`].
#[derive(Debug, Clone)]
#[must_use = "a CASE is only usable after otherwise()"]
pub struct CaseWhen<E: Entity, T> {
    /// Predicate and value of each branch, alternating.
    nodes: Vec<ExprNode>,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E: Entity, T: DbValue> CaseWhen<E, T> {
    /// Adds `WHEN predicate THEN value`, tried after the branches before it.
    pub fn when(mut self, predicate: impl Into<ColumnExpr<E>>, value: T) -> Self {
        self.nodes.push(predicate.into().into_node());
        self.nodes.push(value_node(&value));
        self
    }

    /// Adds `ELSE value` and ends the expression.
    pub fn otherwise(mut self, value: T) -> AggregateExpr<E, T> {
        self.nodes.push(value_node(&value));
        AggregateExpr::from_node(ExprNode::combine(self.nodes, |exprs| {
            let mut case = CaseStatement::new();
            let mut exprs = exprs.into_iter();
            while let Some(expr) = exprs.next() {
                case = match exprs.next() {
                    Some(value) => case.case(expr, value),
                    None => case.finally(expr),
                };
            }
            SimpleExpr::Case(Box::new(case))
        }))
    }
}

fn value_node<T: DbValue>(value: &T) -> ExprNode {
    let value = value.to_value();
    match custom_store_type::<T>() {
        None => ExprNode::ready(value),
        Some(custom) => ExprNode::per_backend(value.clone().into(), move |backend| {
            cast_operand(custom, backend, &value)
        }),
    }
}

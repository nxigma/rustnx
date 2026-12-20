use std::fmt;
use std::marker::PhantomData;

use sea_query::{Expr, ExprTrait, Func, LikeExpr, SimpleExpr};

use crate::entity::{Entity, col};
use crate::value::{ColumnInput, DbValue};

/// Typed handle for a mapped entity column.
///
/// The derive macro creates one associated constant per mapped field:
/// `Order::TOTAL_AMOUNT: Column<Order, i64>`.
pub struct Column<E: Entity, T: DbValue> {
    name: &'static str,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E: Entity, T: DbValue> Column<E, T> {
    /// Creates a column handle mapped to `name`.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _marker: PhantomData,
        }
    }

    /// Returns the database column name.
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<E: Entity, T: DbValue> Clone for Column<E, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E: Entity, T: DbValue> Copy for Column<E, T> {}

impl<E: Entity, T: DbValue> fmt::Debug for Column<E, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Column").field(&self.name).finish()
    }
}

/// A boolean SQL expression bound to entity `E`.
///
/// Pass it to `DbQuery::filter`, `DbSet::execute_update`, or
/// `DbSet::execute_delete`.
#[derive(Debug, Clone)]
pub struct ColumnExpr<E: Entity> {
    expr: SimpleExpr,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> From<SimpleExpr> for ColumnExpr<E> {
    fn from(expr: SimpleExpr) -> Self {
        Self::new(expr)
    }
}

impl<E: Entity> ColumnExpr<E> {
    fn new(expr: impl Into<SimpleExpr>) -> Self {
        Self {
            expr: expr.into(),
            _marker: PhantomData,
        }
    }

    /// Combines two predicates with `AND`.
    pub fn and(self, other: Self) -> Self {
        Self::new(self.expr.and(other.expr))
    }

    /// Combines two predicates with `OR`.
    pub fn or(self, other: Self) -> Self {
        Self::new(self.expr.or(other.expr))
    }

    /// Returns the underlying `sea_query` expression.
    pub fn into_simple_expr(self) -> SimpleExpr {
        self.expr
    }
}

impl<E: Entity, T: DbValue> Column<E, T> {
    fn col_expr(self) -> Expr {
        Expr::col(col(self.name))
    }

    /// Builds `column IS NULL`.
    pub fn is_null(self) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().is_null())
    }

    /// Builds `column IS NOT NULL`.
    pub fn is_not_null(self) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().is_not_null())
    }

    /// Builds `column LIKE pattern`.
    pub fn like(self, pattern: impl Into<String>) -> ColumnExpr<E> {
        ColumnExpr::new(
            self.col_expr()
                .like(LikeExpr::new(pattern.into()).escape('\\')),
        )
    }

    /// Builds `column LIKE '%suffix'`, escaping LIKE wildcards in `suffix`.
    pub fn ends_with(self, suffix: &str) -> ColumnExpr<E> {
        let escaped = escape_like(suffix);
        self.like(format!("%{escaped}"))
    }

    /// Builds `column LIKE 'prefix%'`, escaping LIKE wildcards in `prefix`.
    pub fn starts_with(self, prefix: &str) -> ColumnExpr<E> {
        let escaped = escape_like(prefix);
        self.like(format!("{escaped}%"))
    }
}

impl<E: Entity, T: DbValue> Column<E, T> {
    /// Builds `COUNT(column)`.
    pub fn count(self) -> AggregateExpr<E, i64> {
        AggregateExpr::new(self.col_expr().count())
    }

    /// Builds `MIN(column)`.
    pub fn min(self) -> AggregateExpr<E, T> {
        AggregateExpr::new(self.col_expr().min())
    }

    /// Builds `MAX(column)`.
    pub fn max(self) -> AggregateExpr<E, T> {
        AggregateExpr::new(self.col_expr().max())
    }
}

impl<E: Entity, T: DbValue> Column<E, T>
where
    T: Numeric,
{
    /// Builds `SUM(column)`.
    pub fn sum(self) -> AggregateExpr<E, T> {
        AggregateExpr::new(self.col_expr().sum())
    }

    /// Builds `AVG(column)`.
    pub fn avg(self) -> AggregateExpr<E, f64> {
        AggregateExpr::new(Func::avg(self.col_expr()))
    }
}

impl<E: Entity, T: ColumnInput> Column<E, T> {
    /// Builds `column = value`.
    pub fn eq(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().eq(T::input_to_value(value.into())))
    }

    /// Builds `column <> value`.
    pub fn ne(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().ne(T::input_to_value(value.into())))
    }

    /// Builds `column > value`.
    pub fn gt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().gt(T::input_to_value(value.into())))
    }

    /// Builds `column >= value`.
    pub fn ge(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().gte(T::input_to_value(value.into())))
    }

    /// Builds `column < value`.
    pub fn lt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().lt(T::input_to_value(value.into())))
    }

    /// Builds `column <= value`.
    pub fn le(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().lte(T::input_to_value(value.into())))
    }
}

fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Numeric column types that support SQL `SUM` and `AVG`.
pub trait Numeric {}
impl Numeric for i16 {}
impl Numeric for i32 {}
impl Numeric for i64 {}
impl Numeric for f32 {}
impl Numeric for f64 {}
#[cfg(feature = "decimal")]
impl Numeric for rust_decimal::Decimal {}

/// Typed SQL aggregate expression over entity `E`.
#[derive(Debug, Clone)]
pub struct AggregateExpr<E: Entity, T> {
    expr: SimpleExpr,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E: Entity, T> AggregateExpr<E, T> {
    fn new(expr: impl Into<SimpleExpr>) -> Self {
        Self {
            expr: expr.into(),
            _marker: PhantomData,
        }
    }

    pub(crate) fn simple_expr(&self) -> SimpleExpr {
        self.expr.clone()
    }

    /// Returns the underlying `sea_query` expression.
    pub fn into_simple_expr(self) -> SimpleExpr {
        self.expr
    }
}

impl<E: Entity, T> AggregateExpr<E, T>
where
    T: ColumnInput,
{
    /// Builds `aggregate = value`.
    pub fn eq(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(ExprTrait::eq(self.expr, T::input_to_value(value.into())))
    }

    /// Builds `aggregate <> value`.
    pub fn ne(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(ExprTrait::ne(self.expr, T::input_to_value(value.into())))
    }

    /// Builds `aggregate > value`.
    pub fn gt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(ExprTrait::gt(self.expr, T::input_to_value(value.into())))
    }

    /// Builds `aggregate >= value`.
    pub fn ge(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(ExprTrait::gte(self.expr, T::input_to_value(value.into())))
    }

    /// Builds `aggregate < value`.
    pub fn lt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(ExprTrait::lt(self.expr, T::input_to_value(value.into())))
    }

    /// Builds `aggregate <= value`.
    pub fn le(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        ColumnExpr::new(ExprTrait::lte(self.expr, T::input_to_value(value.into())))
    }
}

/// Builds a `COUNT(*)` aggregate expression for entity `E`.
pub fn count<E: Entity>() -> AggregateExpr<E, i64> {
    AggregateExpr::new(Expr::col(sea_query::Asterisk).count())
}

use std::fmt;
use std::marker::PhantomData;

use sea_query::{Expr, LikeExpr, SimpleExpr, Value};

use crate::entity::{Entity, col};

/// Typed handle for a mapped entity column.
///
/// The derive macro creates one associated constant per mapped field:
/// `Order::TOTAL_AMOUNT: Column<Order, i64>`.
pub struct Column<E: Entity, T> {
    name: &'static str,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E: Entity, T> Column<E, T> {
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

impl<E: Entity, T> Clone for Column<E, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E: Entity, T> Copy for Column<E, T> {}

impl<E: Entity, T> fmt::Debug for Column<E, T> {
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

impl<E: Entity, T> Column<E, T> {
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

impl<E: Entity, T> Column<E, T>
where
    T: Into<Value>,
{
    /// Builds `column = value`.
    pub fn eq(self, value: T) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().eq(value.into()))
    }

    /// Builds `column <> value`.
    pub fn ne(self, value: T) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().ne(value.into()))
    }

    /// Builds `column > value`.
    pub fn gt(self, value: T) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().gt(value.into()))
    }

    /// Builds `column >= value`.
    pub fn ge(self, value: T) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().gte(value.into()))
    }

    /// Builds `column < value`.
    pub fn lt(self, value: T) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().lt(value.into()))
    }

    /// Builds `column <= value`.
    pub fn le(self, value: T) -> ColumnExpr<E> {
        ColumnExpr::new(self.col_expr().lte(value.into()))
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

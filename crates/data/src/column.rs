use std::fmt;
use std::marker::PhantomData;

use sea_query::{Alias, Expr, ExprTrait, Func, LikeExpr, SimpleExpr};

use crate::backend::DbBackend;
use crate::entity::{Entity, col};
use crate::navigation::ExprNode;
use crate::value::ColumnType;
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
    node: ExprNode,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> From<SimpleExpr> for ColumnExpr<E> {
    fn from(expr: SimpleExpr) -> Self {
        Self::new(expr)
    }
}

impl<E: Entity> ColumnExpr<E> {
    fn new(expr: impl Into<SimpleExpr>) -> Self {
        Self::from_node(ExprNode::ready(expr))
    }

    pub(crate) fn from_node(node: ExprNode) -> Self {
        Self {
            node,
            _marker: PhantomData,
        }
    }

    pub(crate) fn into_node(self) -> ExprNode {
        self.node
    }

    /// Combines two predicates with `AND`.
    pub fn and(self, other: Self) -> Self {
        Self::from_node(self.node.zip(other.node, |left, right| left.and(right)))
    }

    /// Combines two predicates with `OR`.
    pub fn or(self, other: Self) -> Self {
        Self::from_node(self.node.zip(other.node, |left, right| left.or(right)))
    }

    /// Negates the predicate (`NOT ...`): `Customer::ORDERS.any().not()`, the same as
    /// `!Customer::ORDERS.any()`, without importing `std::ops::Not`.
    #[allow(clippy::should_implement_trait)] // `std::ops::Not` is implemented as well.
    pub fn not(self) -> Self {
        !self
    }

    /// Returns the underlying `sea_query` expression.
    ///
    /// # Panics
    ///
    /// Panics when the predicate uses a navigation (`any_where`, `then`, ...): those are
    /// resolved against the model when the query runs.
    pub fn into_simple_expr(self) -> SimpleExpr {
        self.node
            .expect_ready("ColumnExpr::into_simple_expr: the predicate")
    }
}

/// Negates the predicate (`NOT ...`): `!Order::ITEMS.any()`.
impl<E: Entity> std::ops::Not for ColumnExpr<E> {
    type Output = Self;

    fn not(self) -> Self {
        Self::from_node(self.node.map(|expr| expr.not()))
    }
}

impl<E: Entity, T: DbValue> Column<E, T> {
    pub(crate) fn col_expr(self) -> Expr {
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

    /// Builds `column ILIKE pattern`, the case-insensitive `LIKE` of PostgreSQL.
    ///
    /// `%` and `_` in `pattern` are wildcards, as in [`Column::like`]; the pattern is a bound
    /// parameter. Needs the `postgres` feature. Queries on other backends fail with
    /// [`DataError::UnsupportedBackend`](crate::DataError::UnsupportedBackend); their `LIKE`
    /// already ignores case, depending on the collation (MySQL) or for ASCII (SQLite).
    #[cfg(feature = "postgres")]
    pub fn ilike(self, pattern: impl Into<String>) -> ColumnExpr<E> {
        use sea_query::extension::postgres::PgExpr;

        // No `ESCAPE`: sea-query would parenthesize it, which PostgreSQL rejects after
        // `ILIKE`, and backslash is the default there.
        let expr = self.col_expr().ilike(LikeExpr::new(pattern.into()));
        ColumnExpr::from_node(ExprNode::postgres_only("ilike", expr))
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

    /// Builds `COUNT(DISTINCT column)`: the number of different values, not counting `NULL`.
    pub fn count_distinct(self) -> AggregateExpr<E, i64> {
        AggregateExpr::new(self.col_expr().count_distinct())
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
    /// Builds `SUM(column)`, cast back to the column's integer type where the database
    /// widens it (PostgreSQL `NUMERIC`, MySQL `DECIMAL`).
    pub fn sum(self) -> AggregateExpr<E, T> {
        let sum: SimpleExpr = self.col_expr().sum();
        let fallback = sum.clone();
        AggregateExpr::from_node(ExprNode::per_backend(fallback, move |backend| {
            sum_for::<T>(sum.clone(), backend)
        }))
    }

    /// Builds `AVG(column)` as a double-precision value on every backend.
    pub fn avg(self) -> AggregateExpr<E, f64> {
        let avg: SimpleExpr = Func::avg(self.col_expr()).into();
        let fallback = avg.clone();
        AggregateExpr::from_node(ExprNode::per_backend(fallback, move |backend| {
            avg_for(avg.clone(), backend)
        }))
    }
}

/// The custom store type of `T`, when it is a [`CustomColumnType`](crate::CustomColumnType).
pub(crate) fn custom_store_type<T: DbValue>() -> Option<crate::value::CustomStoreType> {
    match T::column_type() {
        ColumnType::Custom(custom) => Some(custom),
        _ => None,
    }
}

/// `value`, cast to the custom type's parameter type on `backend` when it has one.
pub(crate) fn cast_operand(
    custom: crate::value::CustomStoreType,
    backend: DbBackend,
    value: &sea_query::Value,
) -> SimpleExpr {
    match custom.parameter_cast(backend) {
        Some(type_name) => Expr::val(value.clone()).cast_as(Alias::new(type_name)),
        None => value.clone().into(),
    }
}

impl<E: Entity, T: ColumnInput> Column<E, T> {
    /// `column <op> value`, casting the value for custom types that need it.
    fn compare_value(
        self,
        value: sea_query::Value,
        op: fn(Expr, SimpleExpr) -> SimpleExpr,
    ) -> ColumnExpr<E> {
        let column = self.col_expr();
        let Some(custom) = custom_store_type::<T>() else {
            return ColumnExpr::new(op(column, value.into()));
        };
        let fallback = op(column.clone(), value.clone().into());
        ColumnExpr::from_node(ExprNode::per_backend(fallback, move |backend| {
            op(column.clone(), cast_operand(custom, backend, &value))
        }))
    }

    /// Builds `column = value`.
    pub fn eq(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        self.compare_value(T::input_to_value(value.into()), |column, value| {
            column.eq(value)
        })
    }

    /// Builds `column <> value`.
    pub fn ne(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        self.compare_value(T::input_to_value(value.into()), |column, value| {
            column.ne(value)
        })
    }

    /// Builds `column > value`.
    pub fn gt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        self.compare_value(T::input_to_value(value.into()), |column, value| {
            column.gt(value)
        })
    }

    /// Builds `column >= value`.
    pub fn ge(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        self.compare_value(T::input_to_value(value.into()), |column, value| {
            column.gte(value)
        })
    }

    /// Builds `column < value`.
    pub fn lt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        self.compare_value(T::input_to_value(value.into()), |column, value| {
            column.lt(value)
        })
    }

    /// Builds `column <= value`.
    pub fn le(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        self.compare_value(T::input_to_value(value.into()), |column, value| {
            column.lte(value)
        })
    }

    /// Builds `column IN (values...)` (LINQ `values.Contains(column)`).
    ///
    /// An empty list matches no rows.
    pub fn is_in<I>(self, values: I) -> ColumnExpr<E>
    where
        I: IntoIterator,
        I::Item: Into<T::Input>,
    {
        let values: Vec<_> = values
            .into_iter()
            .map(|value| T::input_to_value(value.into()))
            .collect();
        if values.is_empty() {
            return ColumnExpr::new(Expr::cust("1 = 0"));
        }
        let column = self.col_expr();
        let Some(custom) = custom_store_type::<T>() else {
            return ColumnExpr::new(column.is_in(values));
        };
        let fallback: SimpleExpr = column.clone().is_in(values.clone());
        ColumnExpr::from_node(ExprNode::per_backend(fallback, move |backend| {
            let operands = values
                .iter()
                .map(|value| cast_operand(custom, backend, value));
            column.clone().is_in(operands)
        }))
    }

    /// Builds `column NOT IN (values...)`.
    ///
    /// An empty list matches every row.
    pub fn not_in<I>(self, values: I) -> ColumnExpr<E>
    where
        I: IntoIterator,
        I::Item: Into<T::Input>,
    {
        let values: Vec<_> = values
            .into_iter()
            .map(|value| T::input_to_value(value.into()))
            .collect();
        if values.is_empty() {
            return ColumnExpr::new(Expr::cust("1 = 1"));
        }
        let column = self.col_expr();
        let Some(custom) = custom_store_type::<T>() else {
            return ColumnExpr::new(column.is_not_in(values));
        };
        let fallback: SimpleExpr = column.clone().is_not_in(values.clone());
        ColumnExpr::from_node(ExprNode::per_backend(fallback, move |backend| {
            let operands = values
                .iter()
                .map(|value| cast_operand(custom, backend, value));
            column.clone().is_not_in(operands)
        }))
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

/// Casts an integer `SUM` back to the column's type where the database widens it.
pub(crate) fn sum_for<T: DbValue>(sum: SimpleExpr, backend: DbBackend) -> SimpleExpr {
    let target = match (backend, T::column_type()) {
        (DbBackend::Postgres, ColumnType::SmallInt) => "SMALLINT",
        (DbBackend::Postgres, ColumnType::Integer) => "INTEGER",
        (DbBackend::Postgres, ColumnType::BigInt) => "BIGINT",
        (DbBackend::Mysql, ColumnType::SmallInt | ColumnType::Integer | ColumnType::BigInt) => {
            "SIGNED"
        }
        _ => return sum,
    };
    sum.cast_as(Alias::new(target))
}

/// Casts `AVG` to a double, which the databases otherwise return as a decimal for integers.
pub(crate) fn avg_for(avg: SimpleExpr, backend: DbBackend) -> SimpleExpr {
    match backend {
        DbBackend::Postgres => avg.cast_as(Alias::new("DOUBLE PRECISION")),
        DbBackend::Mysql => avg.cast_as(Alias::new("DOUBLE")),
        _ => avg,
    }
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

/// Typed SQL aggregate, or a [`case`](crate::case) expression, over entity `E`.
#[derive(Debug, Clone)]
pub struct AggregateExpr<E: Entity, T> {
    node: ExprNode,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E: Entity, T> AggregateExpr<E, T> {
    fn new(expr: impl Into<SimpleExpr>) -> Self {
        Self::from_node(ExprNode::ready(expr))
    }

    pub(crate) fn from_node(node: ExprNode) -> Self {
        Self {
            node,
            _marker: PhantomData,
        }
    }

    pub(crate) fn node(&self) -> ExprNode {
        self.node.clone()
    }

    pub(crate) fn simple_expr(&self) -> SimpleExpr {
        self.node
            .clone()
            .expect_ready("AggregateExpr::selection_exprs: the aggregate")
    }

    /// Returns the underlying `sea_query` expression.
    ///
    /// # Panics
    ///
    /// Panics for navigation aggregates (`Customer::ORDERS.count()`), which are resolved
    /// against the model when the query runs.
    pub fn into_simple_expr(self) -> SimpleExpr {
        self.node
            .expect_ready("AggregateExpr::into_simple_expr: the aggregate")
    }

    fn compare(
        self,
        f: impl Fn(SimpleExpr) -> SimpleExpr + Send + Sync + 'static,
    ) -> ColumnExpr<E> {
        ColumnExpr::from_node(self.node.map(f))
    }
}

impl<E: Entity, T> AggregateExpr<E, T>
where
    T: ColumnInput,
{
    /// Builds `aggregate = value`.
    pub fn eq(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        let value = T::input_to_value(value.into());
        self.compare(move |expr| ExprTrait::eq(expr, value.clone()))
    }

    /// Builds `aggregate <> value`.
    pub fn ne(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        let value = T::input_to_value(value.into());
        self.compare(move |expr| ExprTrait::ne(expr, value.clone()))
    }

    /// Builds `aggregate > value`.
    pub fn gt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        let value = T::input_to_value(value.into());
        self.compare(move |expr| ExprTrait::gt(expr, value.clone()))
    }

    /// Builds `aggregate >= value`.
    pub fn ge(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        let value = T::input_to_value(value.into());
        self.compare(move |expr| ExprTrait::gte(expr, value.clone()))
    }

    /// Builds `aggregate < value`.
    pub fn lt(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        let value = T::input_to_value(value.into());
        self.compare(move |expr| ExprTrait::lt(expr, value.clone()))
    }

    /// Builds `aggregate <= value`.
    pub fn le(self, value: impl Into<T::Input>) -> ColumnExpr<E> {
        let value = T::input_to_value(value.into());
        self.compare(move |expr| ExprTrait::lte(expr, value.clone()))
    }
}

/// Types that compare as the same SQL type: equal, or differing only in `Option`.
pub trait SameSqlType<U> {}
impl<T> SameSqlType<T> for T {}
impl<T> SameSqlType<Option<T>> for T {}
impl<T> SameSqlType<T> for Option<T> {}

/// Comparisons between two aggregates of the same group. A `NULL` on either side does not
/// match.
impl<E: Entity, T> AggregateExpr<E, T> {
    /// Builds `aggregate = other`.
    pub fn eq_expr<U>(self, other: AggregateExpr<E, U>) -> ColumnExpr<E>
    where
        T: SameSqlType<U>,
    {
        ColumnExpr::from_node(self.node.zip(other.node, ExprTrait::eq))
    }

    /// Builds `aggregate <> other`.
    pub fn ne_expr<U>(self, other: AggregateExpr<E, U>) -> ColumnExpr<E>
    where
        T: SameSqlType<U>,
    {
        ColumnExpr::from_node(self.node.zip(other.node, ExprTrait::ne))
    }

    /// Builds `aggregate > other`.
    pub fn gt_expr<U>(self, other: AggregateExpr<E, U>) -> ColumnExpr<E>
    where
        T: SameSqlType<U>,
    {
        ColumnExpr::from_node(self.node.zip(other.node, ExprTrait::gt))
    }

    /// Builds `aggregate >= other`.
    pub fn ge_expr<U>(self, other: AggregateExpr<E, U>) -> ColumnExpr<E>
    where
        T: SameSqlType<U>,
    {
        ColumnExpr::from_node(self.node.zip(other.node, ExprTrait::gte))
    }

    /// Builds `aggregate < other`.
    pub fn lt_expr<U>(self, other: AggregateExpr<E, U>) -> ColumnExpr<E>
    where
        T: SameSqlType<U>,
    {
        ColumnExpr::from_node(self.node.zip(other.node, ExprTrait::lt))
    }

    /// Builds `aggregate <= other`.
    pub fn le_expr<U>(self, other: AggregateExpr<E, U>) -> ColumnExpr<E>
    where
        T: SameSqlType<U>,
    {
        ColumnExpr::from_node(self.node.zip(other.node, ExprTrait::lte))
    }
}

/// Builds a `COUNT(*)` aggregate expression for entity `E`.
pub fn count<E: Entity>() -> AggregateExpr<E, i64> {
    AggregateExpr::new(Expr::col(sea_query::Asterisk).count())
}

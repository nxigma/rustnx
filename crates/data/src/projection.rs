use sea_query::SimpleExpr;

use crate::backend::DbRow;
use crate::column::{AggregateExpr, Column};
use crate::entity::Entity;
use crate::error::Result;
use crate::navigation::{ExprNode, NavigationValue};
use crate::value::{ColumnRef, DbValue};

/// Decodes a projected SQL row into a tuple, named DTO, or scalar value.
///
/// Tuples and `#[derive(FromRow)]` DTOs implement this trait. The query's
/// selected columns are consumed positionally from left to right.
pub trait Projection: Sized {
    /// Number of SQL columns consumed by this projection.
    const COLUMN_COUNT: usize;

    /// Decodes this projection from `row`, starting at column `offset`.
    fn from_projected_row(row: &DbRow, offset: usize) -> Result<Self>;
}

/// Convenience trait for decoding a value from column zero of a SQL row.
pub trait FromRow: Sized {
    /// Decodes the value from a SQL row.
    fn from_row(row: &DbRow) -> Result<Self>;
}

impl<T> FromRow for T
where
    T: Projection,
{
    fn from_row(row: &DbRow) -> Result<Self> {
        Self::from_projected_row(row, 0)
    }
}

macro_rules! impl_scalar_projection {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Projection for $ty {
                const COLUMN_COUNT: usize = 1;

                fn from_projected_row(row: &DbRow, offset: usize) -> Result<Self> {
                    <$ty as DbValue>::from_row(row, ColumnRef::Index(offset))
                }
            }
        )+
    };
}

impl_scalar_projection!(bool, f32, f64, i16, i32, i64, String, Vec<u8>);

#[cfg(feature = "uuid")]
impl_scalar_projection!(uuid::Uuid);

#[cfg(feature = "chrono")]
impl_scalar_projection!(
    chrono::DateTime<chrono::Utc>,
    chrono::NaiveDateTime,
    chrono::NaiveDate,
    chrono::NaiveTime,
);

#[cfg(feature = "time")]
impl_scalar_projection!(
    time::OffsetDateTime,
    time::PrimitiveDateTime,
    time::Date,
    time::Time,
);

#[cfg(feature = "decimal")]
impl_scalar_projection!(rust_decimal::Decimal);

#[cfg(feature = "json")]
impl_scalar_projection!(serde_json::Value);

#[cfg(feature = "json")]
impl<T> Projection for crate::value::Json<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static,
{
    const COLUMN_COUNT: usize = 1;

    fn from_projected_row(row: &DbRow, offset: usize) -> Result<Self> {
        <Self as DbValue>::from_row(row, ColumnRef::Index(offset))
    }
}

impl<T> Projection for Option<T>
where
    T: DbValue,
{
    const COLUMN_COUNT: usize = 1;

    fn from_projected_row(row: &DbRow, offset: usize) -> Result<Self> {
        <Self as DbValue>::from_row(row, ColumnRef::Index(offset))
    }
}

macro_rules! impl_projection_tuple {
    ($(($ty:ident, $value:ident)),+ $(,)?) => {
        impl<$($ty),+> Projection for ($($ty,)+)
        where
            $($ty: Projection),+
        {
            const COLUMN_COUNT: usize = 0 $(+ <$ty as Projection>::COLUMN_COUNT)+;

            fn from_projected_row(row: &DbRow, offset: usize) -> Result<Self> {
                let mut __offset = offset;
                $(
                    let $value = <$ty as Projection>::from_projected_row(row, __offset)?;
                    __offset += <$ty as Projection>::COLUMN_COUNT;
                )+
                Ok(($($value,)+))
            }
        }
    };
}

impl_projection_tuple!((T0, a));
impl_projection_tuple!((T0, a), (T1, b));
impl_projection_tuple!((T0, a), (T1, b), (T2, c));
impl_projection_tuple!((T0, a), (T1, b), (T2, c), (T3, d));
impl_projection_tuple!((T0, a), (T1, b), (T2, c), (T3, d), (T4, e));
impl_projection_tuple!((T0, a), (T1, b), (T2, c), (T3, d), (T4, e), (T5, f));
impl_projection_tuple!(
    (T0, a),
    (T1, b),
    (T2, c),
    (T3, d),
    (T4, e),
    (T5, f),
    (T6, g)
);
impl_projection_tuple!(
    (T0, a),
    (T1, b),
    (T2, c),
    (T3, d),
    (T4, e),
    (T5, f),
    (T6, g),
    (T7, h)
);
impl_projection_tuple!(
    (T0, a),
    (T1, b),
    (T2, c),
    (T3, d),
    (T4, e),
    (T5, f),
    (T6, g),
    (T7, h),
    (T8, i)
);
impl_projection_tuple!(
    (T0, a),
    (T1, b),
    (T2, c),
    (T3, d),
    (T4, e),
    (T5, f),
    (T6, g),
    (T7, h),
    (T8, i),
    (T9, j)
);
impl_projection_tuple!(
    (T0, a),
    (T1, b),
    (T2, c),
    (T3, d),
    (T4, e),
    (T5, f),
    (T6, g),
    (T7, h),
    (T8, i),
    (T9, j),
    (T10, k)
);
impl_projection_tuple!(
    (T0, a),
    (T1, b),
    (T2, c),
    (T3, d),
    (T4, e),
    (T5, f),
    (T6, g),
    (T7, h),
    (T8, i),
    (T9, j),
    (T10, k),
    (T11, l)
);

/// Converts typed selection expressions into SQL projection expressions.
pub trait SelectExpression<E: Entity> {
    /// Returns the SQL expressions in projection order.
    fn selection_exprs(&self) -> Vec<SimpleExpr>;

    #[doc(hidden)]
    fn selection_nodes(&self) -> Vec<ExprNode> {
        self.selection_exprs()
            .into_iter()
            .map(ExprNode::ready)
            .collect()
    }
}

impl<E: Entity, T: DbValue> SelectExpression<E> for Column<E, T> {
    fn selection_exprs(&self) -> Vec<SimpleExpr> {
        vec![sea_query::Expr::col(self.name()).into()]
    }
}

impl<E: Entity, T> SelectExpression<E> for AggregateExpr<E, T> {
    fn selection_exprs(&self) -> Vec<SimpleExpr> {
        vec![self.simple_expr()]
    }

    fn selection_nodes(&self) -> Vec<ExprNode> {
        vec![self.node()]
    }
}

impl<E: Entity, T> SelectExpression<E> for NavigationValue<E, T> {
    /// # Panics
    ///
    /// Always: navigation values are resolved against the model when the query runs.
    fn selection_exprs(&self) -> Vec<SimpleExpr> {
        vec![
            self.node()
                .expect_ready("NavigationValue::selection_exprs: the value"),
        ]
    }

    fn selection_nodes(&self) -> Vec<ExprNode> {
        vec![self.node()]
    }
}

macro_rules! impl_select_expression_tuple {
    ($(($ty:ident, $idx:tt)),+ $(,)?) => {
        impl<E, $($ty),+> SelectExpression<E> for ($($ty,)+)
        where
            E: Entity,
            $($ty: SelectExpression<E>),+
        {
            fn selection_exprs(&self) -> Vec<SimpleExpr> {
                let mut exprs = Vec::new();
                $(exprs.extend(self.$idx.selection_exprs());)+
                exprs
            }

            fn selection_nodes(&self) -> Vec<ExprNode> {
                let mut nodes = Vec::new();
                $(nodes.extend(self.$idx.selection_nodes());)+
                nodes
            }
        }
    };
}

impl_select_expression_tuple!((T0, 0));
impl_select_expression_tuple!((T0, 0), (T1, 1));
impl_select_expression_tuple!((T0, 0), (T1, 1), (T2, 2));
impl_select_expression_tuple!((T0, 0), (T1, 1), (T2, 2), (T3, 3));
impl_select_expression_tuple!((T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4));
impl_select_expression_tuple!((T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4), (T5, 5));
impl_select_expression_tuple!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6)
);
impl_select_expression_tuple!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7)
);
impl_select_expression_tuple!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8)
);
impl_select_expression_tuple!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9)
);
impl_select_expression_tuple!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10)
);
impl_select_expression_tuple!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11)
);

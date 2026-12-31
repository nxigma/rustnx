//! Row-value comparisons: `row((Event::DAY, Event::ID)).lt((day, id))`.

use sea_query::{BinOper, Expr, SimpleExpr, Value};

use crate::column::{Column, ColumnExpr, cast_operand, custom_store_type};
use crate::entity::Entity;
use crate::navigation::ExprNode;
use crate::value::{ColumnInput, CustomStoreType};

mod sealed {
    pub trait Sealed {}
}

/// Column tuples accepted by [`row`]: two to six columns of one entity.
pub trait RowColumns: sealed::Sealed {}

/// Several columns compared as one SQL row value; created by [`row`].
#[derive(Debug, Clone, Copy)]
pub struct RowExpr<C> {
    columns: C,
}

/// Compares two to six columns as one row value: `row((A, B)).lt((x, y))` renders
/// `(a, b) < (x, y)`.
///
/// Rows compare column by column from the left, like tuples in Rust, which is the filter
/// that keyset pagination needs:
///
/// ```ignore
/// let page = db.events.query()
///     .filter(row((Event::OCCURRED_AT, Event::ID)).lt((last.occurred_at, last.id)))
///     .order_by_desc(Event::OCCURRED_AT)
///     .then_by_desc(Event::ID)
///     .take(20)
///     .to_list()
///     .await?;
/// ```
///
/// Every column must be sorted in the same direction. A row whose comparison reaches a
/// `NULL` does not match. Works on PostgreSQL, MySQL, and SQLite.
pub fn row<C: RowColumns>(columns: C) -> RowExpr<C> {
    RowExpr { columns }
}

type Operand = (Option<CustomStoreType>, Value);

fn operand<T: ColumnInput>(value: impl Into<T::Input>) -> Operand {
    (custom_store_type::<T>(), T::input_to_value(value.into()))
}

fn compare<E: Entity>(columns: Vec<Expr>, op: BinOper, operands: Vec<Operand>) -> ColumnExpr<E> {
    let columns = SimpleExpr::Tuple(columns.into_iter().map(Into::into).collect());
    let plain = operands.iter().map(|(_, value)| value.clone().into());
    let expr = columns
        .clone()
        .binary(op, SimpleExpr::Tuple(plain.collect()));
    if operands.iter().all(|(custom, _)| custom.is_none()) {
        return ColumnExpr::from(expr);
    }
    ColumnExpr::from_node(ExprNode::per_backend(expr, move |backend| {
        let values = operands.iter().map(|(custom, value)| match custom {
            Some(custom) => cast_operand(*custom, backend, value),
            None => value.clone().into(),
        });
        columns
            .clone()
            .binary(op, SimpleExpr::Tuple(values.collect()))
    }))
}

macro_rules! impl_row {
    ($(($ty:ident, $input:ident, $idx:tt)),+) => {
        impl<E: Entity, $($ty: ColumnInput),+> sealed::Sealed for ($(Column<E, $ty>,)+) {}
        impl<E: Entity, $($ty: ColumnInput),+> RowColumns for ($(Column<E, $ty>,)+) {}

        impl<E: Entity, $($ty: ColumnInput),+> RowExpr<($(Column<E, $ty>,)+)> {
            /// Builds `(columns) < (values)`.
            pub fn lt<$($input: Into<$ty::Input>),+>(self, values: ($($input,)+)) -> ColumnExpr<E> {
                self.compare(BinOper::SmallerThan, values)
            }

            /// Builds `(columns) <= (values)`.
            pub fn le<$($input: Into<$ty::Input>),+>(self, values: ($($input,)+)) -> ColumnExpr<E> {
                self.compare(BinOper::SmallerThanOrEqual, values)
            }

            /// Builds `(columns) > (values)`.
            pub fn gt<$($input: Into<$ty::Input>),+>(self, values: ($($input,)+)) -> ColumnExpr<E> {
                self.compare(BinOper::GreaterThan, values)
            }

            /// Builds `(columns) >= (values)`.
            pub fn ge<$($input: Into<$ty::Input>),+>(self, values: ($($input,)+)) -> ColumnExpr<E> {
                self.compare(BinOper::GreaterThanOrEqual, values)
            }

            fn compare<$($input: Into<$ty::Input>),+>(
                self,
                op: BinOper,
                values: ($($input,)+),
            ) -> ColumnExpr<E> {
                compare(
                    vec![$(self.columns.$idx.col_expr()),+],
                    op,
                    vec![$(operand::<$ty>(values.$idx)),+],
                )
            }
        }
    };
}

impl_row!((T0, V0, 0), (T1, V1, 1));
impl_row!((T0, V0, 0), (T1, V1, 1), (T2, V2, 2));
impl_row!((T0, V0, 0), (T1, V1, 1), (T2, V2, 2), (T3, V3, 3));
impl_row!(
    (T0, V0, 0),
    (T1, V1, 1),
    (T2, V2, 2),
    (T3, V3, 3),
    (T4, V4, 4)
);
impl_row!(
    (T0, V0, 0),
    (T1, V1, 1),
    (T2, V2, 2),
    (T3, V3, 3),
    (T4, V4, 4),
    (T5, V5, 5)
);

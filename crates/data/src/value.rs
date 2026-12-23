use sea_query::Value;

use crate::backend::DbRow;
use crate::error::Result;

#[cfg(any(feature = "decimal", feature = "json"))]
use crate::error::DataError;

/// Column reference passed to [`DbValue::from_row`]: either a column name or 0-based index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnRef<'a> {
    Name(&'a str),
    Index(usize),
}

impl DbRow {
    fn try_get_ref<'r, T>(&'r self, column: ColumnRef<'_>) -> Result<T>
    where
        T: crate::backend::DbDecode<'r>,
    {
        match column {
            ColumnRef::Name(name) => self.get(name),
            ColumnRef::Index(index) => self.get_at(index),
        }
    }

    fn is_null_ref(&self, column: ColumnRef<'_>) -> Result<bool> {
        match column {
            ColumnRef::Name(name) => self.is_null(name),
            ColumnRef::Index(index) => self.is_null(index),
        }
    }
}

/// Store type recorded on [`ColumnMetadata`](crate::ColumnMetadata) for schema generation and diffing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ColumnType {
    Boolean,
    SmallInt,
    Integer,
    BigInt,
    Float,
    Double,
    String(Option<u32>),
    Bytes,
    Uuid,
    DateTime,
    Date,
    Time,
    Decimal(Option<(u8, u8)>),
    Json,
}

impl ColumnType {
    /// Returns the typed `sea_query::Value::*(None)` representation for `NULL` binding.
    pub fn null_value(self) -> Value {
        match self {
            Self::Boolean => Value::Bool(None),
            Self::SmallInt => Value::SmallInt(None),
            Self::Integer => Value::Int(None),
            Self::BigInt => Value::BigInt(None),
            Self::Float => Value::Float(None),
            Self::Double => Value::Double(None),
            Self::String(_) => Value::String(None),
            Self::Bytes => Value::Bytes(None),
            #[cfg(feature = "uuid")]
            Self::Uuid => Value::Uuid(None),
            #[cfg(not(feature = "uuid"))]
            Self::Uuid => Value::String(None),
            #[cfg(feature = "chrono")]
            Self::DateTime => Value::ChronoDateTimeUtc(None),
            #[cfg(all(not(feature = "chrono"), feature = "time"))]
            Self::DateTime => Value::TimeDateTimeWithTimeZone(None),
            #[cfg(all(not(feature = "chrono"), not(feature = "time")))]
            Self::DateTime => Value::String(None),
            #[cfg(feature = "chrono")]
            Self::Date => Value::ChronoDate(None),
            #[cfg(all(not(feature = "chrono"), feature = "time"))]
            Self::Date => Value::TimeDate(None),
            #[cfg(all(not(feature = "chrono"), not(feature = "time")))]
            Self::Date => Value::String(None),
            #[cfg(feature = "chrono")]
            Self::Time => Value::ChronoTime(None),
            #[cfg(all(not(feature = "chrono"), feature = "time"))]
            Self::Time => Value::TimeTime(None),
            #[cfg(all(not(feature = "chrono"), not(feature = "time")))]
            Self::Time => Value::String(None),
            #[cfg(feature = "decimal")]
            Self::Decimal(_) => Value::Decimal(None),
            #[cfg(not(feature = "decimal"))]
            Self::Decimal(_) => Value::String(None),
            #[cfg(feature = "json")]
            Self::Json => Value::Json(None),
            #[cfg(not(feature = "json"))]
            Self::Json => Value::String(None),
        }
    }

    /// Applies a `max_length` facet when this type is `String`.
    pub const fn with_max_length(self, max_length: Option<u32>) -> Self {
        match self {
            Self::String(_) => Self::String(max_length),
            other => other,
        }
    }

    /// Applies `(precision, scale)` facets when this type is `Decimal`.
    pub const fn with_precision_scale(self, precision: Option<u8>, scale: Option<u8>) -> Self {
        match self {
            Self::Decimal(existing) => match (precision, scale) {
                (Some(p), Some(s)) => Self::Decimal(Some((p, s))),
                (Some(p), None) => Self::Decimal(Some((p, 0))),
                _ => Self::Decimal(existing),
            },
            other => other,
        }
    }
}

/// Column type contract for entity fields, typed queries, projections, and domain conversions.
pub trait DbValue: Sized + Send + Sync + 'static {
    /// The `sea_query::Value` used to bind and compare this value.
    fn to_value(&self) -> Value;

    /// Decodes this value from a row column of any supported driver.
    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self>;

    /// Store type for model metadata (`ColumnType::BigInt`, `ColumnType::Uuid`, ...).
    fn column_type() -> ColumnType;
}

/// Maps a [`Column`](crate::Column) type to the Rust input type accepted by query filters and setters.
///
/// For normal [`DbValue`] types `Input` is `Self`; for [`Converted<C>`] `Input` is `C::Model`.
pub trait ColumnInput: DbValue {
    type Input: Send + Sync + 'static;

    fn input_to_value(input: Self::Input) -> Value;
}

macro_rules! impl_self_column_input {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ColumnInput for $ty {
                type Input = Self;

                fn input_to_value(input: Self) -> Value {
                    input.to_value()
                }
            }
        )+
    };
}

impl_self_column_input!(bool, i16, i32, i64, f32, f64, String, Vec<u8>);

impl<T: DbValue> ColumnInput for Option<T> {
    type Input = Self;

    fn input_to_value(input: Self) -> Value {
        input.to_value()
    }
}

#[cfg(feature = "uuid")]
impl_self_column_input!(uuid::Uuid);

#[cfg(feature = "chrono")]
impl_self_column_input!(
    chrono::DateTime<chrono::Utc>,
    chrono::NaiveDateTime,
    chrono::NaiveDate,
    chrono::NaiveTime,
);

#[cfg(feature = "time")]
impl_self_column_input!(
    time::OffsetDateTime,
    time::PrimitiveDateTime,
    time::Date,
    time::Time,
);

#[cfg(feature = "decimal")]
impl_self_column_input!(rust_decimal::Decimal);

#[cfg(feature = "json")]
impl_self_column_input!(serde_json::Value);

#[cfg(feature = "json")]
impl<T> ColumnInput for Json<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static,
{
    type Input = Self;

    fn input_to_value(input: Self) -> Value {
        input.to_value()
    }
}

macro_rules! impl_primitive_db_value {
    ($($ty:ty => $col_ty:expr),+ $(,)?) => {
        $(
            impl DbValue for $ty {
                fn to_value(&self) -> Value {
                    Value::from(self.clone())
                }

                fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
                    row.try_get_ref(column)
                }

                fn column_type() -> ColumnType {
                    $col_ty
                }
            }
        )+
    };
}

impl_primitive_db_value!(
    bool => ColumnType::Boolean,
    i16 => ColumnType::SmallInt,
    i32 => ColumnType::Integer,
    i64 => ColumnType::BigInt,
    f32 => ColumnType::Float,
    f64 => ColumnType::Double,
    String => ColumnType::String(None),
    Vec<u8> => ColumnType::Bytes,
);

impl<T: DbValue> DbValue for Option<T> {
    fn to_value(&self) -> Value {
        match self {
            Some(value) => value.to_value(),
            None => T::column_type().null_value(),
        }
    }

    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        if row.is_null_ref(column)? {
            Ok(None)
        } else {
            T::from_row(row, column).map(Some)
        }
    }

    fn column_type() -> ColumnType {
        T::column_type()
    }
}

/// Converts between an external domain type (`Model`) and a [`DbValue`] column type (`Provider`).
///
/// Apply to an entity field with `#[column(converter = MyConverter)]`.
pub trait ValueConverter: Send + Sync + 'static {
    type Model: Send + Sync + 'static;
    type Provider: DbValue;

    fn to_provider(model: &Self::Model) -> Self::Provider;
    fn from_provider(provider: Self::Provider) -> Result<Self::Model>;
}

/// Typed column marker for fields using a [`ValueConverter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted<C: ValueConverter>(pub C::Model);

impl<C: ValueConverter> DbValue for Converted<C> {
    fn to_value(&self) -> Value {
        C::to_provider(&self.0).to_value()
    }

    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        let provider = C::Provider::from_row(row, column)?;
        C::from_provider(provider).map(Self)
    }

    fn column_type() -> ColumnType {
        C::Provider::column_type()
    }
}

impl<C: ValueConverter> ColumnInput for Converted<C> {
    type Input = C::Model;

    fn input_to_value(input: Self::Input) -> Value {
        C::to_provider(&input).to_value()
    }
}

#[cfg(feature = "uuid")]
impl DbValue for uuid::Uuid {
    fn to_value(&self) -> Value {
        Value::Uuid(Some(Box::new(*self)))
    }

    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        row.try_get_ref(column)
    }

    fn column_type() -> ColumnType {
        ColumnType::Uuid
    }
}

#[cfg(feature = "chrono")]
impl_primitive_db_value!(
    chrono::DateTime<chrono::Utc> => ColumnType::DateTime,
    chrono::NaiveDateTime => ColumnType::DateTime,
    chrono::NaiveDate => ColumnType::Date,
    chrono::NaiveTime => ColumnType::Time,
);

#[cfg(feature = "time")]
impl_primitive_db_value!(
    time::OffsetDateTime => ColumnType::DateTime,
    time::PrimitiveDateTime => ColumnType::DateTime,
    time::Date => ColumnType::Date,
    time::Time => ColumnType::Time,
);

#[cfg(feature = "decimal")]
impl DbValue for rust_decimal::Decimal {
    fn to_value(&self) -> Value {
        Value::Decimal(Some(Box::new(*self)))
    }

    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        #[cfg(feature = "sqlite")]
        if let Some(sqlite_row) = row.as_sqlite() {
            use sqlx::Row as _;
            let text: String = match column {
                ColumnRef::Name(name) => sqlite_row.try_get(name)?,
                ColumnRef::Index(idx) => sqlite_row.try_get(idx)?,
            };
            return text.parse::<Self>().map_err(|err| {
                DataError::Database(sqlx::Error::ColumnDecode {
                    index: format!("{column:?}"),
                    source: Box::new(err),
                })
            });
        }
        #[cfg(feature = "postgres")]
        if let Some(pg_row) = row.as_postgres() {
            use sqlx::Row as _;
            return Ok(match column {
                ColumnRef::Name(name) => pg_row.try_get(name)?,
                ColumnRef::Index(idx) => pg_row.try_get(idx)?,
            });
        }
        #[cfg(feature = "mysql")]
        if let Some(mysql_row) = row.as_mysql() {
            use sqlx::Row as _;
            return Ok(match column {
                ColumnRef::Name(name) => mysql_row.try_get(name)?,
                ColumnRef::Index(idx) => mysql_row.try_get(idx)?,
            });
        }
        #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mysql")))]
        let _ = (row, column);
        Err(DataError::Database(sqlx::Error::Configuration(
            "no database driver feature enabled".into(),
        )))
    }

    fn column_type() -> ColumnType {
        ColumnType::Decimal(None)
    }
}

#[cfg(feature = "json")]
impl DbValue for serde_json::Value {
    fn to_value(&self) -> Value {
        Value::Json(Some(Box::new(self.clone())))
    }

    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        row.try_get_ref(column)
    }

    fn column_type() -> ColumnType {
        ColumnType::Json
    }
}

/// Typed JSON column wrapper (`JSONB` on PostgreSQL, `JSON` on MySQL, `TEXT` on SQLite).
#[cfg(feature = "json")]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Json<T>(pub T);

#[cfg(feature = "json")]
impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

#[cfg(feature = "json")]
impl<T> std::ops::Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(feature = "json")]
impl<T> std::ops::DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(feature = "json")]
impl<T> DbValue for Json<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static,
{
    fn to_value(&self) -> Value {
        let json_value = serde_json::to_value(&self.0)
            .expect("Json<T> field must serialize cleanly to serde_json::Value");
        Value::Json(Some(Box::new(json_value)))
    }

    fn from_row(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        let json_value: serde_json::Value = row.try_get_ref(column)?;
        let decoded = serde_json::from_value(json_value).map_err(|err| {
            DataError::Database(sqlx::Error::ColumnDecode {
                index: format!("{column:?}"),
                source: Box::new(err),
            })
        })?;
        Ok(Self(decoded))
    }

    fn column_type() -> ColumnType {
        ColumnType::Json
    }
}

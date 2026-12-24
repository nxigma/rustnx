use rustnx_hosting::DiError;
use thiserror::Error;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DataError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("entity not found")]
    NotFound,

    #[error("concurrency conflict: {0}")]
    ConcurrencyConflict(String),

    #[error("invalid entity configuration: {0}")]
    InvalidEntity(String),

    #[error("migration error: {0}")]
    Migration(String),

    #[error("transaction error: {0}")]
    Transaction(String),

    #[error("dependency injection error: {0}")]
    Di(#[from] DiError),

    /// A feature the connected database does not support, such as `distinct_on` outside
    /// PostgreSQL.
    #[error("{feature} is not supported on {backend:?}")]
    UnsupportedBackend {
        backend: crate::backend::DbBackend,
        feature: &'static str,
    },
}

pub type Result<T> = std::result::Result<T, DataError>;

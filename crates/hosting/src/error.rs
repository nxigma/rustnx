#[derive(Debug, Clone, thiserror::Error)]
pub enum DiError {
    #[error("service {0} is not registered")]
    NotRegistered(&'static str),

    #[error("circular dependency detected while resolving {0}")]
    CircularDependency(&'static str),

    #[error("service factory for {0} failed: {1}")]
    Factory(&'static str, String),

    #[error("service {0} was resolved with an unexpected concrete type")]
    TypeMismatch(&'static str),
}

pub type Result<T> = std::result::Result<T, DiError>;

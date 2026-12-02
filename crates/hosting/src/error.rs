#[derive(Debug, Clone, thiserror::Error)]
pub enum DiError {
    #[error("service {0} is not registered")]
    NotRegistered(&'static str),

    #[error("circular dependency detected while resolving {0}")]
    CircularDependency(&'static str),

    #[error("service factory for {0} failed: {1}")]
    Factory(&'static str, String),

    #[error("scoped service {0} cannot be resolved from the root provider")]
    ScopedFromRoot(&'static str),

    #[error("scoped service {dependency} cannot be resolved inside singleton {singleton}")]
    CaptiveDependency {
        singleton: &'static str,
        dependency: &'static str,
    },

    #[error("service {0} was resolved with an unexpected concrete type")]
    TypeMismatch(&'static str),

    #[error("service provider has already been disposed")]
    Disposed,

    #[error("one or more errors occurred while disposing services: {0}")]
    DisposeFailed(String),

    #[error("configuration error: {0}")]
    Configuration(String),

    #[error("options validation failed: {0}")]
    OptionsValidation(String),

    #[error("host lifecycle error: {0}")]
    Host(String),
}

pub type Result<T> = std::result::Result<T, DiError>;

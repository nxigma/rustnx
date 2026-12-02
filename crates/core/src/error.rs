use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no Cargo.toml found in this directory or any parent directory")]
    ManifestNotFound,

    #[error("failed to read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid Cargo manifest {path}: {source}")]
    Manifest {
        path: PathBuf,
        #[source]
        source: toml_edit::TomlError,
    },

    #[error("{0} is not a Cargo workspace (missing [workspace] in Cargo.toml)")]
    NotAWorkspace(PathBuf),

    #[error("project directory {0} already exists and is not empty")]
    TargetExists(PathBuf),

    #[error("{0} does not contain a Cargo.toml")]
    MissingPackageManifest(PathBuf),

    #[error("project path {path} is outside workspace root {root}")]
    OutsideWorkspace { path: PathBuf, root: PathBuf },

    #[error("invalid project name {name:?}: {reason}")]
    InvalidProjectName { name: String, reason: String },

    #[error("invalid workspace manifest {path}: {reason}")]
    InvalidManifest { path: PathBuf, reason: String },

    #[error("cargo metadata failed: {0}")]
    CargoMetadata(#[from] cargo_metadata::Error),

    #[error("cargo metadata did not include a resolved dependency graph")]
    MissingResolve,

    #[error("dependency cycle detected: {0}")]
    DependencyCycle(String),

    #[error("package {0:?} not found in workspace")]
    PackageNotFound(String),

    #[error("invalid package reference: {0}")]
    InvalidReference(String),
}

pub type Result<T> = std::result::Result<T, Error>;

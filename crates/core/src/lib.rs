#![doc = include_str!("../README.md")]

pub mod affected;
pub mod boundaries;
pub mod error;
pub mod graph;
pub mod manifest;
pub mod scaffold;
pub mod workspace;

pub use affected::{Affected, AffectedError, AffectedOptions, AffectedPackage, AffectedReason};
pub use boundaries::{BoundaryError, BoundaryViolation};
pub use error::{Error, Result};
pub use graph::DependencyGraph;
pub use scaffold::{CreateProjectOptions, ProjectTemplate, create_project};
pub use workspace::Workspace;

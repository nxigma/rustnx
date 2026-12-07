use std::fmt;

use thiserror::Error;

/// Identifies an undocumented Rust type referenced by a route or response schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndocumentedSchema {
    pub method: String,
    pub path: String,
    pub location: String,
    pub type_name: String,
}

impl fmt::Display for UndocumentedSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} ({}): {}",
            self.method, self.path, self.location, self.type_name
        )
    }
}

/// Errors produced during OpenAPI 3.1 schema resolution and document generation.
#[derive(Debug, Error)]
pub enum OpenApiError {
    #[error("strict OpenAPI check failed; missing schema registration for:\n{}", format_undocumented(.0))]
    UndocumentedSchemas(Vec<UndocumentedSchema>),

    #[error(
        "OpenAPI component schema name conflict for '{name}': '{first_type}' collides with '{second_type}' (rename via OpenApiOptions::with_schema_reference_id or use NameConflictPolicy::UseSchemaId)"
    )]
    SchemaNameConflict {
        name: String,
        first_type: String,
        second_type: String,
    },

    #[error("invalid OpenAPI component schema name '{name}': must match ^[A-Za-z0-9._-]+$")]
    InvalidComponentName { name: String },

    #[error(
        "cannot inline recursive schema '{name}' ({type_name}); recursive types must be emitted as component $refs"
    )]
    RecursiveInlineSchema { name: String, type_name: String },

    #[error(
        "unsupported OpenAPI parameter schema on {method} {path} ({binding_source}{}): {reason}",
        format_field(.field.as_deref())
    )]
    UnsupportedParameterSchema {
        method: String,
        path: String,
        binding_source: String,
        field: Option<String>,
        reason: String,
    },

    #[error("invalid OpenAPI doc override path '{doc_path}' on {method} {path}: {reason}")]
    InvalidDocOverridePath {
        method: String,
        path: String,
        doc_path: String,
        reason: String,
    },

    #[error("failed to write OpenAPI document: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to serialize OpenAPI document: {0}")]
    Serialization(#[from] serde_json::Error),
}

fn format_undocumented(items: &[UndocumentedSchema]) -> String {
    items
        .iter()
        .map(|item| format!("  - {item}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_field(field: Option<&str>) -> String {
    match field {
        Some(name) => format!(" field '{name}'"),
        None => String::new(),
    }
}

/// Convenient result alias for [`OpenApiError`].
pub type Result<T> = std::result::Result<T, OpenApiError>;

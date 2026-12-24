#![doc = include_str!("../README.md")]

pub mod docs_override;
pub mod document;
pub mod error;
pub mod ext;
pub mod generator;
pub mod options;
pub mod params;
pub mod registry;
#[cfg(feature = "scalar")]
pub mod scalar;

pub use docs_override::{OpenApiEndpointDocs, PropertyDocs, RequestBodyDocs};
pub use document::{
    Components, MediaTypeObject, OPENAPI_3_1_DIALECT, OPENAPI_VERSION, OpenApiContact,
    OpenApiDocument, OpenApiInfo, OpenApiLicense, OpenApiServer, Operation, ParameterIn,
    ParameterObject, PathItem, RequestBodyObject, ResponseObject, TagObject,
};
pub use error::{OpenApiError, Result, UndocumentedSchema};
pub use ext::{
    DEFAULT_OPENAPI_PATH, OpenApiEndpointHandler, OpenApiFromRequest, OpenApiRouteExt,
    OpenApiRouteGroupExt, OpenApiWebApplicationExt,
};
pub use generator::{export_openapi_document, generate_openapi_document};
pub use options::{OpenApiOptions, OpenApiWebApplicationBuilderExt};
pub use params::{convert_path_pattern, extract_path_params};
pub use registry::{
    NameConflictPolicy, OpenApiSchemaEntry, OpenApiSchemaRegistry, PROBLEM_DETAILS_SCHEMA_NAME,
    SchemaNameContext, SchemaReferenceAction, SchemaReferenceIdFn, is_valid_component_name,
    problem_details_schema, sanitize_component_name,
};
#[cfg(feature = "scalar")]
pub use scalar::{
    DEFAULT_SCALAR_CDN_URL, DEFAULT_SCALAR_PATH, ScalarOptions, ScalarWebApplicationExt,
    render_scalar_page,
};
pub use schemars::{self, JsonSchema};

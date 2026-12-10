use std::any::TypeId;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};

use rustnx_web::WebApplicationBuilder;
use schemars::JsonSchema;
use serde_json::{Value, json};

use crate::document::{OPENAPI_3_1_DIALECT, OpenApiInfo, OpenApiServer, TagObject};
use crate::registry::{
    NameConflictPolicy, OpenApiSchemaEntry, SchemaNameContext, SchemaReferenceAction,
    SchemaReferenceIdFn,
};

/// Configuration options for generating OpenAPI 3.1 documents.
#[derive(Clone)]
#[non_exhaustive]
pub struct OpenApiOptions {
    pub info: OpenApiInfo,
    pub json_schema_dialect: Option<String>,
    pub servers: Vec<OpenApiServer>,
    pub tags: Vec<TagObject>,
    pub strict: bool,
    pub conflict_policy: NameConflictPolicy,
    pub schema_reference_id: Option<SchemaReferenceIdFn>,
    pub component_schemas: BTreeMap<String, Value>,
    pub security_schemes: BTreeMap<String, Value>,
    pub default_security_scheme: String,
    pub registered_schemas: HashMap<TypeId, OpenApiSchemaEntry>,
}

impl Default for OpenApiOptions {
    fn default() -> Self {
        Self {
            info: OpenApiInfo::default(),
            json_schema_dialect: Some(OPENAPI_3_1_DIALECT.to_string()),
            servers: vec![OpenApiServer {
                url: "/".to_string(),
                description: None,
            }],
            tags: Vec::new(),
            strict: false,
            conflict_policy: NameConflictPolicy::FailClosed,
            schema_reference_id: None,
            component_schemas: BTreeMap::new(),
            security_schemes: default_security_schemes(),
            default_security_scheme: "BearerAuth".to_string(),
            registered_schemas: HashMap::new(),
        }
    }
}

impl OpenApiOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_title(&mut self, title: impl Into<String>) -> &mut Self {
        self.info.title = title.into();
        self
    }

    pub fn with_version(&mut self, version: impl Into<String>) -> &mut Self {
        self.info.version = version.into();
        self
    }

    pub fn with_description(&mut self, description: impl Into<String>) -> &mut Self {
        self.info.description = Some(description.into());
        self
    }

    pub fn with_info(&mut self, info: OpenApiInfo) -> &mut Self {
        self.info = info;
        self
    }

    pub fn with_server(
        &mut self,
        url: impl Into<String>,
        description: Option<String>,
    ) -> &mut Self {
        self.servers.push(OpenApiServer {
            url: url.into(),
            description,
        });
        self
    }

    pub fn clear_servers(&mut self) -> &mut Self {
        self.servers.clear();
        self
    }

    pub fn with_tag(&mut self, name: impl Into<String>, description: Option<String>) -> &mut Self {
        self.tags.push(TagObject {
            name: name.into(),
            description,
        });
        self
    }

    /// Enables or disables strict mode. When enabled, routes referencing unregistered
    /// schemas fail document generation, startup checks, and `export_openapi`.
    pub fn with_strict(&mut self, strict: bool) -> &mut Self {
        self.strict = strict;
        self
    }

    /// Controls how colliding schema names across modules are handled.
    pub fn with_name_conflict_policy(&mut self, policy: NameConflictPolicy) -> &mut Self {
        self.conflict_policy = policy;
        self
    }

    /// Customizes component schema naming or forces inlining (`SchemaReferenceAction::Inline`).
    pub fn with_schema_reference_id<F>(&mut self, f: F) -> &mut Self
    where
        F: Fn(&SchemaNameContext<'_>) -> SchemaReferenceAction + Send + Sync + 'static,
    {
        self.schema_reference_id = Some(Arc::new(f));
        self
    }

    /// Registers or overrides a raw schema entry in `components.schemas` by name.
    pub fn with_component_schema(&mut self, name: impl Into<String>, schema: Value) -> &mut Self {
        self.component_schemas.insert(name.into(), schema);
        self
    }

    /// Registers or overrides a named security scheme in `components.securitySchemes`.
    pub fn with_security_scheme(&mut self, name: impl Into<String>, scheme: Value) -> &mut Self {
        self.security_schemes.insert(name.into(), scheme);
        self
    }

    /// Sets the default security scheme name attached to protected endpoints.
    pub fn with_default_security_scheme(&mut self, name: impl Into<String>) -> &mut Self {
        self.default_security_scheme = name.into();
        self
    }

    /// Explicitly registers a `JsonSchema` type into the fallback `TypeId` registry so routes
    /// wired via standard `map_*` methods resolve its schema without `api_*`.
    pub fn register_schema<T>(&mut self) -> &mut Self
    where
        T: JsonSchema + 'static,
    {
        let entry = OpenApiSchemaEntry::of::<T>();
        self.registered_schemas.insert(entry.type_id(), entry);
        self
    }

    pub(crate) fn merged_with(&self, override_opts: &OpenApiOptions) -> OpenApiOptions {
        let mut merged = self.clone();
        if override_opts.info.title != OpenApiInfo::default().title {
            merged.info.title = override_opts.info.title.clone();
        }
        if override_opts.info.version != OpenApiInfo::default().version {
            merged.info.version = override_opts.info.version.clone();
        }
        if override_opts.info.summary.is_some() {
            merged.info.summary = override_opts.info.summary.clone();
        }
        if override_opts.info.description.is_some() {
            merged.info.description = override_opts.info.description.clone();
        }
        if override_opts.info.terms_of_service.is_some() {
            merged.info.terms_of_service = override_opts.info.terms_of_service.clone();
        }
        if override_opts.info.contact.is_some() {
            merged.info.contact = override_opts.info.contact.clone();
        }
        if override_opts.info.license.is_some() {
            merged.info.license = override_opts.info.license.clone();
        }
        if !override_opts.servers.is_empty()
            && override_opts.servers != OpenApiOptions::default().servers
        {
            merged.servers = override_opts.servers.clone();
        }
        merged.tags.extend(override_opts.tags.clone());
        if override_opts.strict {
            merged.strict = true;
        }
        if override_opts.conflict_policy != NameConflictPolicy::default() {
            merged.conflict_policy = override_opts.conflict_policy;
        }
        if override_opts.schema_reference_id.is_some() {
            merged.schema_reference_id = override_opts.schema_reference_id.clone();
        }
        for (k, v) in &override_opts.component_schemas {
            merged.component_schemas.insert(k.clone(), v.clone());
        }
        for (k, v) in &override_opts.security_schemes {
            merged.security_schemes.insert(k.clone(), v.clone());
        }
        if override_opts.default_security_scheme != "BearerAuth" {
            merged.default_security_scheme = override_opts.default_security_scheme.clone();
        }
        for (k, v) in &override_opts.registered_schemas {
            merged.registered_schemas.insert(*k, v.clone());
        }
        merged
    }
}

fn default_security_schemes() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert(
        "BearerAuth".to_string(),
        json!({
            "type": "http",
            "scheme": "bearer",
            "bearerFormat": "JWT"
        }),
    );
    map
}

#[derive(Clone, Default)]
pub(crate) struct OpenApiEndpointSlot {
    pub cache: Arc<RwLock<Option<String>>>,
    pub explicit_options: Option<OpenApiOptions>,
}

#[derive(Clone, Default)]
pub(crate) struct OpenApiSlotStore {
    pub slots: Arc<Mutex<Vec<OpenApiEndpointSlot>>>,
}

/// Extension methods on [`WebApplicationBuilder`] for configuring OpenAPI options.
pub trait OpenApiWebApplicationBuilderExt {
    fn add_openapi_default(&mut self) -> &mut Self;

    fn add_openapi<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut OpenApiOptions);
}

impl OpenApiWebApplicationBuilderExt for WebApplicationBuilder {
    fn add_openapi_default(&mut self) -> &mut Self {
        self.add_openapi(|_| {})
    }

    fn add_openapi<F>(&mut self, configure: F) -> &mut Self
    where
        F: FnOnce(&mut OpenApiOptions),
    {
        let mut options = OpenApiOptions::default();
        configure(&mut options);
        self.services().add_instance(options);
        self.services().add_instance(OpenApiSlotStore::default());
        self
    }
}

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use http::StatusCode;
use rustnx_web::{EndpointInfo, ProblemDetails, RouteMetadata, WebApplication};
use serde_json::{Value, json};
use tracing::warn;

use crate::docs_override::{OpenApiEndpointDocs, apply_property_override};
use crate::document::{
    Components, MediaTypeObject, OPENAPI_VERSION, OpenApiDocument, Operation, ParameterIn,
    ParameterObject, PathItem, RequestBodyObject, ResponseObject,
};
use crate::error::{OpenApiError, Result, UndocumentedSchema};
use crate::options::OpenApiOptions;
use crate::params::{
    convert_path_pattern, expand_query_or_header_parameters, expand_route_parameters,
    extract_path_params, fallback_path_param,
};
use crate::registry::{Direction, OpenApiSchemaRegistry};

pub(crate) const EXCLUDE_METADATA_KEY: &str = "rustnx.openapi.exclude";
pub(crate) const DOCS_METADATA_KEY: &str = "rustnx.openapi.docs";

struct DeferredRequestBodyOverride {
    openapi_path: String,
    method: http::Method,
    docs: OpenApiEndpointDocs,
}

/// Generates an OpenAPI 3.1.0 specification from the registered endpoints of a [`WebApplication`].
pub fn generate_openapi_document(
    app: &WebApplication,
    options: &OpenApiOptions,
) -> Result<OpenApiDocument> {
    let mut registry =
        OpenApiSchemaRegistry::new(options.conflict_policy, options.schema_reference_id.clone());

    let mut endpoints = app.endpoints();
    endpoints.sort_by(|a, b| {
        a.path()
            .cmp(b.path())
            .then_with(|| a.method().as_str().cmp(b.method().as_str()))
    });

    let mut paths: BTreeMap<String, PathItem> = BTreeMap::new();
    let mut collected_tags: HashSet<String> = options.tags.iter().map(|t| t.name.clone()).collect();
    let mut tags = options.tags.clone();
    let mut undocumented: Vec<UndocumentedSchema> = Vec::new();
    let mut deferred_overrides: Vec<DeferredRequestBodyOverride> = Vec::new();
    let mut uses_auth_security = false;
    let antiforgery_service = app.services().get::<rustnx_web::Antiforgery>().ok();
    let antiforgery_default_enforced = app.is_antiforgery_enabled()
        && antiforgery_service
            .as_ref()
            .map(|af| af.options().enforce_by_default)
            .unwrap_or(false);
    let antiforgery_header_name = antiforgery_service
        .as_ref()
        .map(|af| af.options().header_name.as_str())
        .unwrap_or(rustnx_web::DEFAULT_ANTIFORGERY_HEADER_NAME);

    for endpoint in &endpoints {
        if is_excluded(endpoint) {
            continue;
        }

        let openapi_path = convert_path_pattern(endpoint.path());
        let route_entries = collect_route_schema_entries(endpoint.metadata(), options);
        let mut operation = build_operation(
            endpoint,
            &openapi_path,
            options,
            &route_entries,
            &mut registry,
            &mut undocumented,
            &mut uses_auth_security,
            antiforgery_default_enforced,
            antiforgery_header_name,
        )?;

        for tag in &operation.tags {
            if collected_tags.insert(tag.clone()) {
                tags.push(crate::document::TagObject {
                    name: tag.clone(),
                    description: None,
                });
            }
        }

        if let Some(docs) = endpoint
            .metadata()
            .get_metadata::<OpenApiEndpointDocs>(DOCS_METADATA_KEY)
        {
            if let Some(op_id) = &docs.operation_id {
                operation.operation_id = Some(op_id.clone());
            }
            if let Some(deprecated) = docs.deprecated {
                operation.deprecated = Some(deprecated);
            }
            if docs.request_body.is_some() {
                deferred_overrides.push(DeferredRequestBodyOverride {
                    openapi_path: openapi_path.clone(),
                    method: endpoint.method().clone(),
                    docs: docs.clone(),
                });
            }
        }

        let path_item = paths.entry(openapi_path).or_default();
        insert_operation(path_item, endpoint.method(), operation);
    }

    if !undocumented.is_empty() {
        if options.strict {
            return Err(OpenApiError::UndocumentedSchemas(undocumented));
        }

        for missing in &undocumented {
            warn!(
                method = %missing.method,
                path = %missing.path,
                location = %missing.location,
                type_name = %missing.type_name,
                "OpenAPI generation encountered unregistered schema; emitting x-rustnx-undocumented"
            );
        }
    }

    // Apply registered_schemas hooks (such as schema_reference_id Rename/Inline) to any
    // nested types already emitted transitively by schemars.
    for entry in options.registered_schemas.values() {
        let raw_ref = format!("#/components/schemas/{}", entry.schema_name());
        for direction in [Direction::Request, Direction::Response] {
            if registry.has_raw_definition(direction, &raw_ref) {
                let _ = registry.register_entry_for(direction, entry)?;
            }
        }
    }

    let finalized = registry.finalize(&options.component_schemas);

    for path_item in paths.values_mut() {
        for_each_operation_mut(path_item, |op| {
            for param in &mut op.parameters {
                if let Some(schema) = &mut param.schema {
                    finalized.rewrite_value(Direction::Request, schema);
                }
            }
            if let Some(body) = &mut op.request_body {
                for media in body.content.values_mut() {
                    if let Some(schema) = &mut media.schema {
                        finalized.rewrite_value(Direction::Request, schema);
                    }
                }
            }
            for response in op.responses.values_mut() {
                for media in response.content.values_mut() {
                    if let Some(schema) = &mut media.schema {
                        finalized.rewrite_value(Direction::Response, schema);
                    }
                }
            }
        });
    }

    // Apply per-endpoint requestBody overrides via copy-on-write after components finalize
    // so shared component schemas remain unpolluted and $ref lookups hit final component names.
    for deferred in deferred_overrides {
        let Some(path_item) = paths.get_mut(&deferred.openapi_path) else {
            continue;
        };
        let Some(op) = get_operation_mut(path_item, &deferred.method) else {
            continue;
        };
        let Some(body_docs) = deferred.docs.request_body else {
            continue;
        };
        let Some(request_body) = op.request_body.as_mut() else {
            if let Some((doc_path, _)) = body_docs.properties.iter().next() {
                return Err(OpenApiError::InvalidDocOverridePath {
                    method: deferred.method.as_str().to_string(),
                    path: deferred.openapi_path,
                    doc_path: doc_path.clone(),
                    reason: "endpoint has no requestBody".to_string(),
                });
            }
            continue;
        };

        if let Some(description) = body_docs.description {
            request_body.description = Some(description);
        }

        if let Some(example) = body_docs.example {
            for media in request_body.content.values_mut() {
                media.example = Some(example.clone());
            }
        }

        if !body_docs.properties.is_empty() {
            let mut applied_any = false;
            for media in request_body.content.values_mut() {
                let Some(schema) = media.schema.as_mut() else {
                    continue;
                };
                for (doc_path, prop_docs) in &body_docs.properties {
                    apply_property_override(
                        schema,
                        doc_path,
                        prop_docs,
                        &finalized.schemas,
                        deferred.method.as_str(),
                        &deferred.openapi_path,
                    )?;
                }
                applied_any = true;
            }
            if !applied_any && let Some((doc_path, _)) = body_docs.properties.iter().next() {
                return Err(OpenApiError::InvalidDocOverridePath {
                    method: deferred.method.as_str().to_string(),
                    path: deferred.openapi_path,
                    doc_path: doc_path.clone(),
                    reason: "requestBody media type has no schema".to_string(),
                });
            }
        }
    }

    let mut security_schemes = BTreeMap::new();
    if uses_auth_security {
        security_schemes = options.security_schemes.clone();
    } else {
        // Still preserve any user-added custom security schemes outside the default alone,
        // or omit empty securitySchemes cleanly.
        for (name, scheme) in &options.security_schemes {
            if name != "BearerAuth" {
                security_schemes.insert(name.clone(), scheme.clone());
            }
        }
    }

    let components = Components {
        schemas: finalized.schemas,
        security_schemes,
    };

    Ok(OpenApiDocument {
        openapi: OPENAPI_VERSION.to_string(),
        info: options.info.clone(),
        json_schema_dialect: options.json_schema_dialect.clone(),
        servers: options.servers.clone(),
        paths,
        components: if components.is_empty() {
            None
        } else {
            Some(components)
        },
        security: Vec::new(),
        tags,
    })
}

/// Generates and writes the OpenAPI 3.1 JSON document to disk (creating parent directories).
pub fn export_openapi_document(
    app: &WebApplication,
    output_path: impl AsRef<Path>,
    options: &OpenApiOptions,
) -> Result<()> {
    let doc = generate_openapi_document(app, options)?;
    let mut serialized = serde_json::to_string_pretty(&doc)?;
    serialized.push('\n');

    let output_path = output_path.as_ref();
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output_path, serialized)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_operation(
    endpoint: &EndpointInfo<'_>,
    openapi_path: &str,
    options: &OpenApiOptions,
    entries: &HashMap<std::any::TypeId, crate::registry::OpenApiSchemaEntry>,
    registry: &mut OpenApiSchemaRegistry,
    undocumented: &mut Vec<UndocumentedSchema>,
    uses_auth_security: &mut bool,
    antiforgery_default_enforced: bool,
    antiforgery_header_name: &str,
) -> Result<Operation> {
    let metadata = endpoint.metadata();
    let method_str = endpoint.method().as_str();
    let path_param_names = extract_path_params(endpoint.path());
    let mut parameters: Vec<ParameterObject> = Vec::new();
    let mut documented_path_params: HashSet<String> = HashSet::new();
    let mut has_undocumented = false;

    for binding in metadata.bindings() {
        let Some(type_id) = binding.schema().type_id() else {
            has_undocumented = true;
            undocumented.push(UndocumentedSchema {
                method: method_str.to_string(),
                path: openapi_path.to_string(),
                location: format!("{:?}", binding.source()),
                type_name: binding.schema().name().to_string(),
            });
            continue;
        };

        let expanded_schema = if let Some(entry) = entries.get(&type_id) {
            registry.expand_direct_schema(entry)
        } else if let Some(primitive) = registry.resolve_schema(type_id, entries)? {
            primitive
        } else {
            has_undocumented = true;
            undocumented.push(UndocumentedSchema {
                method: method_str.to_string(),
                path: openapi_path.to_string(),
                location: format!("{:?}", binding.source()),
                type_name: binding.schema().name().to_string(),
            });
            continue;
        };

        let source_params = match binding.source() {
            rustnx_web::ParameterSource::Route => expand_route_parameters(
                &expanded_schema,
                &path_param_names,
                registry,
                method_str,
                openapi_path,
            )?,
            rustnx_web::ParameterSource::Query => expand_query_or_header_parameters(
                &expanded_schema,
                ParameterIn::Query,
                registry,
                method_str,
                openapi_path,
            )?,
            rustnx_web::ParameterSource::Header => expand_query_or_header_parameters(
                &expanded_schema,
                ParameterIn::Header,
                registry,
                method_str,
                openapi_path,
            )?,
        };

        for param in source_params {
            if param.location == ParameterIn::Path {
                documented_path_params.insert(param.name.clone());
            }
            parameters.push(param);
        }
    }

    for path_param in path_param_names {
        if !documented_path_params.contains(&path_param) {
            parameters.push(fallback_path_param(path_param));
        }
    }

    let request_body = if let Some(accepts) = metadata.accepts() {
        let schema = match accepts.schema().type_id() {
            Some(type_id) => match registry.resolve_schema(type_id, entries)? {
                Some(resolved) => Some(resolved),
                None => {
                    has_undocumented = true;
                    undocumented.push(UndocumentedSchema {
                        method: method_str.to_string(),
                        path: openapi_path.to_string(),
                        location: format!("requestBody ({})", accepts.content_type()),
                        type_name: accepts.schema().name().to_string(),
                    });
                    None
                }
            },
            None => None,
        };

        let mut content = BTreeMap::new();
        content.insert(
            accepts.content_type().to_string(),
            MediaTypeObject {
                schema,
                example: None,
            },
        );
        Some(RequestBodyObject {
            description: None,
            required: true,
            content,
        })
    } else {
        None
    };

    let mut responses: BTreeMap<String, ResponseObject> = BTreeMap::new();
    for prod in metadata.produces() {
        let status_key = prod.status().as_u16().to_string();
        let description = status_description(prod.status()).to_string();

        let mut content = BTreeMap::new();
        if prod.content_type().is_some() || prod.schema().is_some() {
            let content_type = prod
                .content_type()
                .unwrap_or("application/json")
                .to_string();

            let schema = if let Some(schema_meta) = prod.schema() {
                if let Some(type_id) = schema_meta.type_id() {
                    if let Some(resolved) =
                        registry.resolve_schema_for(Direction::Response, type_id, entries)?
                    {
                        Some(resolved)
                    } else {
                        has_undocumented = true;
                        undocumented.push(UndocumentedSchema {
                            method: method_str.to_string(),
                            path: openapi_path.to_string(),
                            location: format!("response {status_key}"),
                            type_name: schema_meta.name().to_string(),
                        });
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            content.insert(
                content_type,
                MediaTypeObject {
                    schema,
                    example: None,
                },
            );
        }

        responses.insert(
            status_key,
            ResponseObject {
                description,
                content,
            },
        );
    }

    if request_body.is_some() || !parameters.is_empty() {
        responses
            .entry("400".to_string())
            .or_insert_with(|| problem_response("Bad Request", registry));
    }

    #[allow(unused_mut)]
    let mut security: Vec<BTreeMap<String, Vec<String>>> = Vec::new();
    #[cfg(feature = "auth")]
    if let Some(rustnx_auth::AuthorizeRule::RequireAuthorization { .. }) =
        rustnx_auth::endpoint_authorize_rule(metadata)
    {
        *uses_auth_security = true;
        let mut req = BTreeMap::new();
        req.insert(options.default_security_scheme.clone(), Vec::new());
        security.push(req);

        responses
            .entry("401".to_string())
            .or_insert_with(|| problem_response("Unauthorized", registry));
        responses
            .entry("403".to_string())
            .or_insert_with(|| problem_response("Forbidden", registry));
    }
    #[cfg(not(feature = "auth"))]
    let _ = (options, uses_auth_security);

    let is_safe_method = matches!(method_str, "GET" | "HEAD" | "OPTIONS" | "TRACE");
    if !is_safe_method {
        let requires_antiforgery = match rustnx_web::endpoint_antiforgery_requirement(metadata) {
            Some(rustnx_web::AntiforgeryEndpointMetadata::Disabled) => false,
            Some(rustnx_web::AntiforgeryEndpointMetadata::Required) => true,
            None => antiforgery_default_enforced,
        };
        if requires_antiforgery {
            let already_declared = parameters.iter().any(|p| {
                p.location == ParameterIn::Header
                    && p.name.eq_ignore_ascii_case(antiforgery_header_name)
            });
            if !already_declared {
                parameters.push(ParameterObject {
                    name: antiforgery_header_name.to_string(),
                    location: ParameterIn::Header,
                    required: true,
                    description: Some("Antiforgery CSRF request token.".to_string()),
                    style: None,
                    explode: None,
                    schema: Some(serde_json::json!({ "type": "string" })),
                });
            }
            responses
                .entry("403".to_string())
                .or_insert_with(|| problem_response("Forbidden", registry));
        }
    }

    if responses.is_empty() {
        responses.insert(
            "200".to_string(),
            ResponseObject {
                description: "OK".to_string(),
                content: BTreeMap::new(),
            },
        );
    }

    Ok(Operation {
        operation_id: metadata.name().map(ToOwned::to_owned),
        summary: metadata.summary().map(ToOwned::to_owned),
        description: metadata.description().map(ToOwned::to_owned),
        tags: metadata.tags().to_vec(),
        parameters,
        request_body,
        responses,
        deprecated: None,
        security,
        undocumented: has_undocumented.then_some(true),
    })
}

fn problem_response(description: &str, registry: &mut OpenApiSchemaRegistry) -> ResponseObject {
    let mut content = BTreeMap::new();
    content.insert(
        rustnx_web::PROBLEM_JSON_CONTENT_TYPE.to_string(),
        MediaTypeObject {
            schema: Some(registry.problem_details_ref()),
            example: None,
        },
    );
    ResponseObject {
        description: description.to_string(),
        content,
    }
}

fn collect_route_schema_entries(
    metadata: &RouteMetadata,
    options: &OpenApiOptions,
) -> HashMap<std::any::TypeId, crate::registry::OpenApiSchemaEntry> {
    let mut map = options.registered_schemas.clone();
    for (key, value) in metadata.custom_metadata() {
        if crate::registry::OpenApiSchemaEntry::is_metadata_key(key)
            && let Some(entry) = value.downcast_ref::<crate::registry::OpenApiSchemaEntry>()
        {
            map.insert(entry.type_id(), entry.clone());
        }
    }
    map
}

fn is_excluded(endpoint: &EndpointInfo<'_>) -> bool {
    if endpoint
        .metadata()
        .get_metadata::<bool>(EXCLUDE_METADATA_KEY)
        .copied()
        == Some(true)
    {
        return true;
    }

    let path = endpoint.path();
    path == "/openapi/v1.json" || path.starts_with("/scalar") || path.starts_with("/swagger")
}

fn insert_operation(path_item: &mut PathItem, method: &http::Method, operation: Operation) {
    match *method {
        http::Method::GET => path_item.get = Some(operation),
        http::Method::PUT => path_item.put = Some(operation),
        http::Method::POST => path_item.post = Some(operation),
        http::Method::DELETE => path_item.delete = Some(operation),
        http::Method::OPTIONS => path_item.options = Some(operation),
        http::Method::HEAD => path_item.head = Some(operation),
        http::Method::PATCH => path_item.patch = Some(operation),
        _ => {}
    }
}

fn get_operation_mut<'a>(
    path_item: &'a mut PathItem,
    method: &http::Method,
) -> Option<&'a mut Operation> {
    match *method {
        http::Method::GET => path_item.get.as_mut(),
        http::Method::PUT => path_item.put.as_mut(),
        http::Method::POST => path_item.post.as_mut(),
        http::Method::DELETE => path_item.delete.as_mut(),
        http::Method::OPTIONS => path_item.options.as_mut(),
        http::Method::HEAD => path_item.head.as_mut(),
        http::Method::PATCH => path_item.patch.as_mut(),
        _ => None,
    }
}

fn for_each_operation_mut(path_item: &mut PathItem, mut f: impl FnMut(&mut Operation)) {
    for op in [
        &mut path_item.get,
        &mut path_item.put,
        &mut path_item.post,
        &mut path_item.delete,
        &mut path_item.options,
        &mut path_item.head,
        &mut path_item.patch,
    ]
    .into_iter()
    .flatten()
    {
        f(op);
    }
}

fn status_description(status: StatusCode) -> &'static str {
    match status.as_u16() {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => status.canonical_reason().unwrap_or("Response"),
    }
}

pub(crate) fn serialize_document(app: &WebApplication, options: &OpenApiOptions) -> Result<String> {
    let doc = generate_openapi_document(app, options)?;
    serde_json::to_string(&doc).map_err(Into::into)
}

#[allow(dead_code)]
fn _ensure_problem_schema_type_used() -> Value {
    let _ = std::any::TypeId::of::<ProblemDetails>();
    json!({})
}

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::document::{ParameterIn, ParameterObject};
use crate::error::{OpenApiError, Result};
use crate::registry::OpenApiSchemaRegistry;

/// Converts a RustNX path pattern (`:param`, `*rest`, `{param}`, or `{*rest}`) into an
/// OpenAPI `{param}` template.
pub fn convert_path_pattern(pattern: &str) -> String {
    let mut parts = Vec::new();
    for segment in pattern.split('/') {
        if let Some(name) = extract_segment_param(segment) {
            parts.push(format!("{{{name}}}"));
        } else {
            parts.push(segment.to_string());
        }
    }
    parts.join("/")
}

/// Extracts ordered parameter names from `:param`, `*wildcard`, `{param}`, and `{*wildcard}` segments.
pub fn extract_path_params(pattern: &str) -> Vec<String> {
    pattern
        .split('/')
        .filter_map(extract_segment_param)
        .map(ToOwned::to_owned)
        .collect()
}

fn extract_segment_param(segment: &str) -> Option<&str> {
    if let Some(inner) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        if let Some(wild) = inner.strip_prefix('*') {
            return Some(if wild.is_empty() { "rest" } else { wild });
        }
        return (!inner.is_empty()).then_some(inner);
    }

    if let Some(name) = segment.strip_prefix(':') {
        return (!name.is_empty()).then_some(name);
    }

    if let Some(wild) = segment.strip_prefix('*') {
        return Some(if wild.is_empty() { "rest" } else { wild });
    }

    None
}

pub(crate) fn expand_query_or_header_parameters(
    schema: &Value,
    location: ParameterIn,
    registry: &OpenApiSchemaRegistry,
    method: &str,
    route_path: &str,
) -> Result<Vec<ParameterObject>> {
    let source_label = match location {
        ParameterIn::Query => "query",
        ParameterIn::Header => "header",
        ParameterIn::Path => "route",
    };

    let mut properties = BTreeMap::new();
    let mut required = BTreeSet::new();
    collect_object_properties(schema, registry, &mut properties, &mut required, 0).map_err(
        |reason| OpenApiError::UnsupportedParameterSchema {
            method: method.to_string(),
            path: route_path.to_string(),
            binding_source: source_label.to_string(),
            field: None,
            reason,
        },
    )?;

    let mut params = Vec::with_capacity(properties.len());
    for (raw_name, prop_schema) in properties {
        let param_name = if location == ParameterIn::Header && raw_name.contains('_') {
            raw_name.replace('_', "-")
        } else {
            raw_name.clone()
        };

        let (unwrapped, nullable) = unwrap_nullable_schema(&prop_schema);
        let is_required = required.contains(&raw_name) && !nullable;

        validate_parameter_value_schema(&unwrapped, registry, false).map_err(|reason| {
            OpenApiError::UnsupportedParameterSchema {
                method: method.to_string(),
                path: route_path.to_string(),
                binding_source: source_label.to_string(),
                field: Some(raw_name.clone()),
                reason,
            }
        })?;

        let is_array = resolve_schema_target(&unwrapped, registry).is_some_and(is_array_schema);

        let (style, explode) = if location == ParameterIn::Query && is_array {
            (Some("form".to_string()), Some(true))
        } else {
            (None, None)
        };

        params.push(ParameterObject {
            name: param_name,
            location,
            required: is_required,
            description: extract_description(&prop_schema),
            style,
            explode,
            schema: Some(unwrapped),
        });
    }

    Ok(params)
}

pub(crate) fn expand_route_parameters(
    schema: &Value,
    path_params: &[String],
    registry: &OpenApiSchemaRegistry,
    method: &str,
    route_path: &str,
) -> Result<Vec<ParameterObject>> {
    let resolved = resolve_schema_target(schema, registry).unwrap_or(schema);

    // 1. Struct / object binding matching route param names
    if resolved.get("properties").is_some() || resolved.get("allOf").is_some() {
        let mut properties = BTreeMap::new();
        let mut required = BTreeSet::new();
        collect_object_properties(resolved, registry, &mut properties, &mut required, 0).map_err(
            |reason| OpenApiError::UnsupportedParameterSchema {
                method: method.to_string(),
                path: route_path.to_string(),
                binding_source: "route".to_string(),
                field: None,
                reason,
            },
        )?;

        let mut params = Vec::with_capacity(properties.len());
        for (name, prop_schema) in properties {
            let (unwrapped, _) = unwrap_nullable_schema(&prop_schema);
            validate_parameter_value_schema(&unwrapped, registry, true).map_err(|reason| {
                OpenApiError::UnsupportedParameterSchema {
                    method: method.to_string(),
                    path: route_path.to_string(),
                    binding_source: "route".to_string(),
                    field: Some(name.clone()),
                    reason,
                }
            })?;
            params.push(ParameterObject {
                name,
                location: ParameterIn::Path,
                required: true,
                description: extract_description(&prop_schema),
                style: None,
                explode: None,
                schema: Some(unwrapped),
            });
        }
        return Ok(params);
    }

    // 2. Tuple binding (Draft 2020-12 `prefixItems`)
    if let Some(prefix_items) = resolved.get("prefixItems").and_then(Value::as_array) {
        if prefix_items.len() != path_params.len() {
            return Err(OpenApiError::UnsupportedParameterSchema {
                method: method.to_string(),
                path: route_path.to_string(),
                binding_source: "route".to_string(),
                field: None,
                reason: format!(
                    "tuple FromRoute has {} elements, but route pattern has {} parameters",
                    prefix_items.len(),
                    path_params.len()
                ),
            });
        }

        let mut params = Vec::with_capacity(path_params.len());
        for (param_name, item_schema) in path_params.iter().zip(prefix_items.iter()) {
            let (unwrapped, _) = unwrap_nullable_schema(item_schema);
            validate_parameter_value_schema(&unwrapped, registry, true).map_err(|reason| {
                OpenApiError::UnsupportedParameterSchema {
                    method: method.to_string(),
                    path: route_path.to_string(),
                    binding_source: "route".to_string(),
                    field: Some(param_name.clone()),
                    reason,
                }
            })?;
            params.push(ParameterObject {
                name: param_name.clone(),
                location: ParameterIn::Path,
                required: true,
                description: extract_description(item_schema),
                style: None,
                explode: None,
                schema: Some(unwrapped),
            });
        }
        return Ok(params);
    }

    // 3. Single scalar / unit-enum binding
    if path_params.len() != 1 {
        return Err(OpenApiError::UnsupportedParameterSchema {
            method: method.to_string(),
            path: route_path.to_string(),
            binding_source: "route".to_string(),
            field: None,
            reason: format!(
                "scalar FromRoute requires exactly 1 route parameter, found {}",
                path_params.len()
            ),
        });
    }

    let (unwrapped, _) = unwrap_nullable_schema(schema);
    validate_parameter_value_schema(&unwrapped, registry, true).map_err(|reason| {
        OpenApiError::UnsupportedParameterSchema {
            method: method.to_string(),
            path: route_path.to_string(),
            binding_source: "route".to_string(),
            field: Some(path_params[0].clone()),
            reason,
        }
    })?;

    Ok(vec![ParameterObject {
        name: path_params[0].clone(),
        location: ParameterIn::Path,
        required: true,
        description: extract_description(schema),
        style: None,
        explode: None,
        schema: Some(unwrapped),
    }])
}

pub(crate) fn fallback_path_param(name: String) -> ParameterObject {
    ParameterObject {
        name,
        location: ParameterIn::Path,
        required: true,
        description: None,
        style: None,
        explode: None,
        schema: Some(json!({ "type": "string" })),
    }
}

fn collect_object_properties(
    schema: &Value,
    registry: &OpenApiSchemaRegistry,
    properties: &mut BTreeMap<String, Value>,
    required: &mut BTreeSet<String>,
    depth: usize,
) -> std::result::Result<(), String> {
    if depth > 16 {
        return Err("cyclic schema definition in parameter struct".to_string());
    }

    let resolved = resolve_schema_target(schema, registry).unwrap_or(schema);

    if let Some(all_of) = resolved.get("allOf").and_then(Value::as_array) {
        for branch in all_of {
            collect_object_properties(branch, registry, properties, required, depth + 1)?;
        }
    }

    if let Some(props) = resolved.get("properties").and_then(Value::as_object) {
        for (key, value) in props {
            properties.insert(key.clone(), value.clone());
        }
    } else if resolved.get("allOf").is_none() {
        return Err(
            "expected a struct with named fields for FromQuery/FromHeader expansion".to_string(),
        );
    }

    if let Some(req) = resolved.get("required").and_then(Value::as_array) {
        for item in req {
            if let Some(key) = item.as_str() {
                required.insert(key.to_string());
            }
        }
    }

    Ok(())
}

fn validate_parameter_value_schema(
    schema: &Value,
    registry: &OpenApiSchemaRegistry,
    disallow_arrays: bool,
) -> std::result::Result<(), String> {
    let resolved = resolve_schema_target(schema, registry).unwrap_or(schema);

    if resolved.get("properties").is_some()
        || schema_has_type(resolved, "object")
        || resolved.get("additionalProperties").is_some()
    {
        return Err(
            "nested object schemas are not supported in query/header/route parameters".to_string(),
        );
    }

    if let Some(variants) = resolved
        .get("oneOf")
        .or_else(|| resolved.get("anyOf"))
        .and_then(Value::as_array)
    {
        let non_null: Vec<&Value> = variants.iter().filter(|v| !is_null_schema(v)).collect();
        if non_null.len() > 1 || non_null.iter().any(|v| v.get("properties").is_some()) {
            return Err(
                "complex or tagged enums are not supported in query/header/route parameters"
                    .to_string(),
            );
        }
    }

    if is_array_schema(resolved) {
        if disallow_arrays {
            return Err("array types are not supported in route parameters".to_string());
        }
        let Some(items) = resolved.get("items") else {
            return Err("array parameter schema is missing 'items'".to_string());
        };
        let (unwrapped_items, _) = unwrap_nullable_schema(items);
        let resolved_items =
            resolve_schema_target(&unwrapped_items, registry).unwrap_or(&unwrapped_items);
        if is_array_schema(resolved_items) {
            return Err("nested arrays are not supported in query/header parameters".to_string());
        }
        return validate_parameter_value_schema(&unwrapped_items, registry, true);
    }

    Ok(())
}

fn resolve_schema_target<'a>(
    mut value: &'a Value,
    registry: &'a OpenApiSchemaRegistry,
) -> Option<&'a Value> {
    for _ in 0..16 {
        let Some(ref_str) = value.get("$ref").and_then(Value::as_str) else {
            return Some(value);
        };
        value = registry.lookup_raw_definition(ref_str)?;
    }
    None
}

fn unwrap_nullable_schema(schema: &Value) -> (Value, bool) {
    let mut cloned = schema.clone();

    if let Some(Value::Array(types)) = cloned.get("type").cloned() {
        let non_null: Vec<Value> = types
            .iter()
            .filter(|v| v.as_str() != Some("null"))
            .cloned()
            .collect();
        if non_null.len() < types.len() {
            if let Some(obj) = cloned.as_object_mut() {
                if non_null.len() == 1 {
                    obj.insert("type".to_string(), non_null[0].clone());
                } else {
                    obj.insert("type".to_string(), Value::Array(non_null));
                }
            }
            return (cloned, true);
        }
    }

    for keyword in ["anyOf", "oneOf"] {
        if let Some(Value::Array(variants)) = schema.get(keyword) {
            let non_null: Vec<&Value> = variants.iter().filter(|v| !is_null_schema(v)).collect();
            let has_null = non_null.len() < variants.len();
            if has_null && non_null.len() == 1 {
                let mut inner = non_null[0].clone();
                if let (Some(inner_obj), Some(outer_obj)) =
                    (inner.as_object_mut(), schema.as_object())
                {
                    if let Some(desc) = outer_obj.get("description") {
                        inner_obj
                            .entry("description".to_string())
                            .or_insert_with(|| desc.clone());
                    }
                    if let Some(default) = outer_obj.get("default") {
                        inner_obj
                            .entry("default".to_string())
                            .or_insert_with(|| default.clone());
                    }
                }
                return (inner, true);
            }
        }
    }

    (cloned, false)
}

fn is_null_schema(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("null")
}

fn is_array_schema(value: &Value) -> bool {
    schema_has_type(value, "array") || value.get("items").is_some()
}

fn schema_has_type(value: &Value, expected: &str) -> bool {
    match value.get("type") {
        Some(Value::String(s)) => s == expected,
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected)),
        _ => false,
    }
}

fn extract_description(schema: &Value) -> Option<String> {
    schema
        .get("description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

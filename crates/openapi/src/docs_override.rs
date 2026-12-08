use std::collections::BTreeMap;

use serde_json::Value;

use crate::error::{OpenApiError, Result};

const COMPONENT_SCHEMA_PREFIX: &str = "#/components/schemas/";

/// Per-property documentation and schema overrides inside [`RequestBodyDocs`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PropertyDocs {
    pub description: Option<String>,
    pub example: Option<Value>,
    pub deprecated: Option<bool>,
    pub schema_override: Option<Value>,
}

impl PropertyDocs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn example(mut self, example: impl Into<Value>) -> Self {
        self.example = Some(example.into());
        self
    }

    pub fn deprecated(mut self, deprecated: bool) -> Self {
        self.deprecated = Some(deprecated);
        self
    }

    pub fn schema(mut self, schema: Value) -> Self {
        self.schema_override = Some(schema);
        self
    }
}

/// Per-endpoint request body documentation overrides applied via copy-on-write.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestBodyDocs {
    pub description: Option<String>,
    pub example: Option<Value>,
    pub properties: BTreeMap<String, PropertyDocs>,
}

impl RequestBodyDocs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn example(mut self, example: impl Into<Value>) -> Self {
        self.example = Some(example.into());
        self
    }

    pub fn property(mut self, path: impl Into<String>, docs: PropertyDocs) -> Self {
        self.properties.insert(path.into(), docs);
        self
    }
}

/// Endpoint-specific OpenAPI overrides attached via `.with_openapi_docs(...)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenApiEndpointDocs {
    pub operation_id: Option<String>,
    pub deprecated: Option<bool>,
    pub request_body: Option<RequestBodyDocs>,
}

impl OpenApiEndpointDocs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn operation_id(mut self, id: impl Into<String>) -> Self {
        self.operation_id = Some(id.into());
        self
    }

    pub fn deprecated(mut self, deprecated: bool) -> Self {
        self.deprecated = Some(deprecated);
        self
    }

    pub fn request_body(mut self, body: RequestBodyDocs) -> Self {
        self.request_body = Some(body);
        self
    }

    pub fn request_body_description(mut self, description: impl Into<String>) -> Self {
        self.request_body
            .get_or_insert_with(RequestBodyDocs::default)
            .description = Some(description.into());
        self
    }

    pub fn request_body_example(mut self, example: impl Into<Value>) -> Self {
        self.request_body
            .get_or_insert_with(RequestBodyDocs::default)
            .example = Some(example.into());
        self
    }

    pub fn request_body_property(mut self, path: impl Into<String>, docs: PropertyDocs) -> Self {
        self.request_body
            .get_or_insert_with(RequestBodyDocs::default)
            .properties
            .insert(path.into(), docs);
        self
    }
}

/// Applies `docs` overrides along `doc_path` (e.g., `"variants[].sku"`) using copy-on-write
/// when traversing `$ref` nodes so shared `components.schemas` entries remain untouched.
pub(crate) fn apply_property_override(
    root_schema: &mut Value,
    doc_path: &str,
    docs: &PropertyDocs,
    components: &BTreeMap<String, Value>,
    method: &str,
    route_path: &str,
) -> Result<()> {
    if doc_path.trim().is_empty() {
        return Err(OpenApiError::InvalidDocOverridePath {
            method: method.to_string(),
            path: route_path.to_string(),
            doc_path: doc_path.to_string(),
            reason: "property path cannot be empty".to_string(),
        });
    }

    let mut current = root_schema;

    for raw_segment in doc_path.split('.') {
        let (prop_name, traverse_array) = match raw_segment.strip_suffix("[]") {
            Some(name) => (name, true),
            None => (raw_segment, false),
        };

        if prop_name.is_empty() {
            return Err(OpenApiError::InvalidDocOverridePath {
                method: method.to_string(),
                path: route_path.to_string(),
                doc_path: doc_path.to_string(),
                reason: format!("empty property segment in '{raw_segment}'"),
            });
        }

        current = deref_cow(current, components, method, route_path, doc_path)?;
        current = unwrap_nullable_mut(current, components, method, route_path, doc_path)?;

        let Some(props) = current.get_mut("properties").and_then(Value::as_object_mut) else {
            return Err(OpenApiError::InvalidDocOverridePath {
                method: method.to_string(),
                path: route_path.to_string(),
                doc_path: doc_path.to_string(),
                reason: format!("expected object schema with property '{prop_name}'"),
            });
        };

        current = props
            .get_mut(prop_name)
            .ok_or_else(|| OpenApiError::InvalidDocOverridePath {
                method: method.to_string(),
                path: route_path.to_string(),
                doc_path: doc_path.to_string(),
                reason: format!("property '{prop_name}' does not exist on target schema"),
            })?;

        if traverse_array {
            current = deref_cow(current, components, method, route_path, doc_path)?;
            current = unwrap_nullable_mut(current, components, method, route_path, doc_path)?;

            current =
                current
                    .get_mut("items")
                    .ok_or_else(|| OpenApiError::InvalidDocOverridePath {
                        method: method.to_string(),
                        path: route_path.to_string(),
                        doc_path: doc_path.to_string(),
                        reason: format!(
                            "property '{prop_name}' is not an array schema with 'items'"
                        ),
                    })?;
        }
    }

    // Dereference final node before applying schema overrides so $ref siblings are clean
    // when schema_override replaces fields or description/example/deprecated are set.
    if docs.schema_override.is_some()
        || docs.description.is_some()
        || docs.example.is_some()
        || docs.deprecated.is_some()
    {
        current = deref_cow(current, components, method, route_path, doc_path)?;
    }

    if let Some(override_schema) = &docs.schema_override {
        match (current.as_object_mut(), override_schema.as_object()) {
            (Some(target_obj), Some(override_obj)) => {
                for (key, value) in override_obj {
                    target_obj.insert(key.clone(), value.clone());
                }
            }
            _ => *current = override_schema.clone(),
        }
    }

    if let Some(obj) = current.as_object_mut() {
        if let Some(description) = &docs.description {
            obj.insert(
                "description".to_string(),
                Value::String(description.clone()),
            );
        }
        if let Some(example) = &docs.example {
            obj.insert("example".to_string(), example.clone());
        }
        if let Some(deprecated) = docs.deprecated {
            obj.insert("deprecated".to_string(), Value::Bool(deprecated));
        }
    } else {
        return Err(OpenApiError::InvalidDocOverridePath {
            method: method.to_string(),
            path: route_path.to_string(),
            doc_path: doc_path.to_string(),
            reason: "target node is not a JSON schema object".to_string(),
        });
    }

    Ok(())
}

fn deref_cow<'a>(
    node: &'a mut Value,
    components: &BTreeMap<String, Value>,
    method: &str,
    route_path: &str,
    doc_path: &str,
) -> Result<&'a mut Value> {
    let mut depth = 0usize;
    loop {
        let Some(ref_str) = node.get("$ref").and_then(Value::as_str) else {
            return Ok(node);
        };
        depth += 1;
        if depth > 32 {
            return Err(OpenApiError::InvalidDocOverridePath {
                method: method.to_string(),
                path: route_path.to_string(),
                doc_path: doc_path.to_string(),
                reason: format!("cyclic $ref encountered at '{ref_str}'"),
            });
        }
        let Some(component_name) = ref_str.strip_prefix(COMPONENT_SCHEMA_PREFIX) else {
            return Err(OpenApiError::InvalidDocOverridePath {
                method: method.to_string(),
                path: route_path.to_string(),
                doc_path: doc_path.to_string(),
                reason: format!("unsupported $ref target '{ref_str}'"),
            });
        };
        let target =
            components
                .get(component_name)
                .ok_or_else(|| OpenApiError::InvalidDocOverridePath {
                    method: method.to_string(),
                    path: route_path.to_string(),
                    doc_path: doc_path.to_string(),
                    reason: format!("component schema '{component_name}' not found"),
                })?;
        *node = target.clone();
    }
}

fn unwrap_nullable_mut<'a>(
    mut node: &'a mut Value,
    components: &BTreeMap<String, Value>,
    method: &str,
    route_path: &str,
    doc_path: &str,
) -> Result<&'a mut Value> {
    for keyword in ["anyOf", "oneOf"] {
        let non_null_index = node.get(keyword).and_then(Value::as_array).and_then(|arr| {
            let non_null: Vec<usize> = arr
                .iter()
                .enumerate()
                .filter(|(_, item)| !is_null_schema(item))
                .map(|(idx, _)| idx)
                .collect();
            if arr.len() == 2 && non_null.len() == 1 {
                Some(non_null[0])
            } else {
                None
            }
        });

        if let Some(idx) = non_null_index {
            let arr = node
                .get_mut(keyword)
                .and_then(Value::as_array_mut)
                .expect("checked array");
            node = &mut arr[idx];
            return deref_cow(node, components, method, route_path, doc_path);
        }
    }

    Ok(node)
}

fn is_null_schema(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("null")
}

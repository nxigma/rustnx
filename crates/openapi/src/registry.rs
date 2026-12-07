use std::any::TypeId;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use rustnx_web::ProblemDetails;
use schemars::JsonSchema;
use schemars::generate::{SchemaGenerator, SchemaSettings};
use serde_json::{Value, json};

use crate::error::{OpenApiError, Result};

/// Component schema name used for RFC 9457 [`ProblemDetails`].
pub const PROBLEM_DETAILS_SCHEMA_NAME: &str = "ProblemDetails";

const METADATA_KEY_PREFIX: &str = "rustnx.openapi.schema.";
const COMPONENT_REF_PREFIX: &str = "#/components/schemas/";

/// Policy controlling how `rustnx-openapi` handles two distinct Rust types whose default
/// OpenAPI component names collide (for example `billing::User` vs `auth::User`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NameConflictPolicy {
    /// Fail OpenAPI generation when two distinct `TypeId`s resolve to the same component name.
    #[default]
    FailClosed,
    /// Disambiguate colliding types using `JsonSchema::schema_id()` sanitized to component key syntax.
    UseSchemaId,
}

/// Information passed to custom component-naming hooks.
#[derive(Clone, Debug)]
pub struct SchemaNameContext<'a> {
    pub type_id: TypeId,
    pub default_name: &'a str,
    pub schema_id: &'a str,
}

/// Result returned by a [`SchemaReferenceIdFn`] hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaReferenceAction {
    /// Use the default sanitized `JsonSchema::schema_name()`.
    Default,
    /// Emit the schema under a custom component name in `components.schemas`.
    Rename(String),
    /// Inline the schema at usage sites instead of placing it in `components.schemas`.
    Inline,
}

/// Hook type allowing callers to customize or inline generated schema component names.
pub type SchemaReferenceIdFn =
    Arc<dyn Fn(&SchemaNameContext<'_>) -> SchemaReferenceAction + Send + Sync>;

/// Captured schema generator entry stored per type (`TypeId`) on routes or in `OpenApiOptions`.
#[derive(Clone)]
pub struct OpenApiSchemaEntry {
    type_id: TypeId,
    rust_type_name: &'static str,
    schema_name_fn: fn() -> String,
    schema_id_fn: fn() -> String,
    inline_schema_fn: fn() -> bool,
    subschema_fn: fn(&mut SchemaGenerator) -> schemars::Schema,
    direct_schema_fn: fn(&mut SchemaGenerator) -> schemars::Schema,
}

impl OpenApiSchemaEntry {
    pub fn of<T>() -> Self
    where
        T: JsonSchema + 'static,
    {
        Self {
            type_id: TypeId::of::<T>(),
            rust_type_name: std::any::type_name::<T>(),
            schema_name_fn: || T::schema_name().into_owned(),
            schema_id_fn: || T::schema_id().into_owned(),
            inline_schema_fn: || T::inline_schema(),
            subschema_fn: |generator| generator.subschema_for::<T>(),
            direct_schema_fn: |generator| T::json_schema(generator),
        }
    }

    pub fn type_id(&self) -> TypeId {
        self.type_id
    }

    pub fn rust_type_name(&self) -> &'static str {
        self.rust_type_name
    }

    pub fn schema_name(&self) -> String {
        (self.schema_name_fn)()
    }

    pub fn schema_id(&self) -> String {
        (self.schema_id_fn)()
    }

    pub fn inline_schema(&self) -> bool {
        (self.inline_schema_fn)()
    }

    pub(crate) fn metadata_key(&self) -> String {
        format!("{METADATA_KEY_PREFIX}{:?}", self.type_id)
    }

    pub(crate) fn is_metadata_key(key: &str) -> bool {
        key.starts_with(METADATA_KEY_PREFIX)
    }
}

/// Returns the shared RFC 9457 JSON Schema 2020-12 definition for [`ProblemDetails`].
pub fn problem_details_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "type": { "type": "string" },
            "title": { "type": "string" },
            "status": { "type": "integer", "minimum": 100, "maximum": 599 },
            "detail": { "type": ["string", "null"] },
            "instance": { "type": ["string", "null"] }
        },
        "required": ["type", "title", "status"],
        "additionalProperties": true
    })
}

/// Validates an OpenAPI component key against `^[A-Za-z0-9._-]+$`.
pub fn is_valid_component_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Sanitizes an arbitrary Rust/schemars schema name into a valid OpenAPI component key.
pub fn sanitize_component_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;

    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }

    while out.ends_with('_') {
        out.pop();
    }

    if out.is_empty() {
        "Schema".to_string()
    } else {
        out
    }
}

/// Document-scoped `schemars` 1.x generator & `$ref` component registry.
///
/// Enforces:
/// - Single `SchemaGenerator` instance per generated OpenAPI document
/// - Draft 2020-12 schemas routed directly to `#/components/schemas/`
/// - Fail-closed name collision checks (or `UseSchemaId` / `schema_reference_id`)
/// - Clean rejection of recursive inline schemas
pub struct OpenApiSchemaRegistry {
    generator: SchemaGenerator,
    conflict_policy: NameConflictPolicy,
    schema_reference_id: Option<SchemaReferenceIdFn>,
    claimed_names: HashMap<String, (TypeId, &'static str)>,
    type_final_names: HashMap<TypeId, String>,
    raw_to_final_names: HashMap<String, String>,
    inlined_types: HashMap<TypeId, Value>,
    inlined_raw_names: HashMap<String, Value>,
    uses_problem_details: bool,
}

impl OpenApiSchemaRegistry {
    pub fn new(
        conflict_policy: NameConflictPolicy,
        schema_reference_id: Option<SchemaReferenceIdFn>,
    ) -> Self {
        let mut settings = SchemaSettings::draft2020_12();
        settings.definitions_path = "/components/schemas".into();
        settings.meta_schema = None;

        Self {
            generator: SchemaGenerator::new(settings),
            conflict_policy,
            schema_reference_id,
            claimed_names: HashMap::new(),
            type_final_names: HashMap::new(),
            raw_to_final_names: HashMap::new(),
            inlined_types: HashMap::new(),
            inlined_raw_names: HashMap::new(),
            uses_problem_details: false,
        }
    }

    /// Resolves a schema by `TypeId`, falling back to built-in primitives or [`ProblemDetails`]
    /// when no [`OpenApiSchemaEntry`] is explicitly registered.
    pub fn resolve_schema(
        &mut self,
        type_id: TypeId,
        entries: &HashMap<TypeId, OpenApiSchemaEntry>,
    ) -> Result<Option<Value>> {
        if type_id == TypeId::of::<ProblemDetails>() {
            self.uses_problem_details = true;
            return Ok(Some(json!({
                "$ref": format!("{COMPONENT_REF_PREFIX}{PROBLEM_DETAILS_SCHEMA_NAME}")
            })));
        }

        if let Some(entry) = entries.get(&type_id) {
            return self.register_entry(entry).map(Some);
        }

        Ok(builtin_primitive_schema(type_id))
    }

    /// Expands a type's direct JSON Schema using the shared document generator without
    /// inserting the outer container type itself into `components.schemas`.
    pub(crate) fn expand_direct_schema(&mut self, entry: &OpenApiSchemaEntry) -> Value {
        (entry.direct_schema_fn)(&mut self.generator).to_value()
    }

    /// Looks up a raw component definition generated so far by `$ref` string.
    pub(crate) fn lookup_raw_definition(&self, ref_str: &str) -> Option<&Value> {
        let name = extract_component_ref_name_str(ref_str)?;
        self.generator
            .definitions()
            .get(&name)
            .or_else(|| self.inlined_raw_names.get(&name))
    }
    /// Marks `ProblemDetails` as used by the document so it is included in `components.schemas`.
    pub fn problem_details_ref(&mut self) -> Value {
        self.uses_problem_details = true;
        json!({
            "$ref": format!("{COMPONENT_REF_PREFIX}{PROBLEM_DETAILS_SCHEMA_NAME}")
        })
    }

    /// Generates and registers the JSON Schema for an [`OpenApiSchemaEntry`] using the shared
    /// document `SchemaGenerator`.
    pub fn register_entry(&mut self, entry: &OpenApiSchemaEntry) -> Result<Value> {
        if let Some(final_name) = self.type_final_names.get(&entry.type_id) {
            return Ok(json!({
                "$ref": format!("{COMPONENT_REF_PREFIX}{final_name}")
            }));
        }

        if let Some(inlined) = self.inlined_types.get(&entry.type_id) {
            return Ok(inlined.clone());
        }

        // Built-in `ProblemDetails` is always emitted as a shared component unless user overrides it.
        if entry.type_id == TypeId::of::<ProblemDetails>() {
            return Ok(self.problem_details_ref());
        }

        let default_name = default_component_name(&entry.schema_name(), &entry.schema_id());
        let schema_id = entry.schema_id();

        let action = if let Some(hook) = &self.schema_reference_id {
            let ctx = SchemaNameContext {
                type_id: entry.type_id,
                default_name: &default_name,
                schema_id: &schema_id,
            };
            hook(&ctx)
        } else {
            SchemaReferenceAction::Default
        };

        if entry.inline_schema() {
            let val = (entry.direct_schema_fn)(&mut self.generator).to_value();
            return Ok(val);
        }

        match action {
            SchemaReferenceAction::Inline => {
                // Generate with the shared generator so nested named fields still register
                // into components.schemas, while checking for recursive self-$refs.
                let generated_ref = (entry.subschema_fn)(&mut self.generator).to_value();
                let Some(raw_name) = extract_component_ref_name(&generated_ref) else {
                    return Ok(generated_ref);
                };

                let def = self
                    .generator
                    .definitions_mut()
                    .remove(&raw_name)
                    .unwrap_or_else(|| (entry.direct_schema_fn)(&mut self.generator).to_value());

                let self_ref = format!("{COMPONENT_REF_PREFIX}{raw_name}");
                if contains_exact_ref(&def, &self_ref) {
                    return Err(OpenApiError::RecursiveInlineSchema {
                        name: default_name,
                        type_name: entry.rust_type_name.to_string(),
                    });
                }

                self.inlined_raw_names.insert(raw_name, def.clone());
                self.inlined_types.insert(entry.type_id, def.clone());
                Ok(def)
            }
            SchemaReferenceAction::Default | SchemaReferenceAction::Rename(_) => {
                let desired = match action {
                    SchemaReferenceAction::Rename(custom) => {
                        if !is_valid_component_name(&custom) {
                            return Err(OpenApiError::InvalidComponentName { name: custom });
                        }
                        custom
                    }
                    SchemaReferenceAction::Default => sanitize_component_name(&default_name),
                    SchemaReferenceAction::Inline => unreachable!(),
                };

                let final_name = self.claim_component_name(entry, desired, &schema_id)?;

                let generated_ref = (entry.subschema_fn)(&mut self.generator).to_value();
                if let Some(raw_name) = extract_component_ref_name(&generated_ref) {
                    if raw_name != final_name {
                        self.raw_to_final_names.insert(raw_name, final_name.clone());
                    }
                    self.type_final_names
                        .insert(entry.type_id, final_name.clone());
                    Ok(json!({
                        "$ref": format!("{COMPONENT_REF_PREFIX}{final_name}")
                    }))
                } else {
                    Ok(generated_ref)
                }
            }
        }
    }

    fn claim_component_name(
        &mut self,
        entry: &OpenApiSchemaEntry,
        desired: String,
        schema_id: &str,
    ) -> Result<String> {
        if let Some((existing_id, existing_type)) = self.claimed_names.get(&desired) {
            if *existing_id == entry.type_id {
                return Ok(desired);
            }

            match self.conflict_policy {
                NameConflictPolicy::FailClosed => {
                    return Err(OpenApiError::SchemaNameConflict {
                        name: desired,
                        first_type: (*existing_type).to_string(),
                        second_type: entry.rust_type_name.to_string(),
                    });
                }
                NameConflictPolicy::UseSchemaId => {
                    let disambiguated = sanitize_component_name(schema_id);
                    if let Some((other_id, other_type)) = self.claimed_names.get(&disambiguated)
                        && *other_id != entry.type_id
                    {
                        return Err(OpenApiError::SchemaNameConflict {
                            name: disambiguated,
                            first_type: (*other_type).to_string(),
                            second_type: entry.rust_type_name.to_string(),
                        });
                    }
                    self.claimed_names
                        .insert(disambiguated.clone(), (entry.type_id, entry.rust_type_name));
                    return Ok(disambiguated);
                }
            }
        }

        self.claimed_names
            .insert(desired.clone(), (entry.type_id, entry.rust_type_name));
        Ok(desired)
    }

    /// Finalizes `components.schemas`, applies all `$ref` / key rewrites, inserts `ProblemDetails`
    /// if used, and overlays manual `components.schemas` overrides with precedence.
    pub(crate) fn finalize(mut self, manual_schemas: &BTreeMap<String, Value>) -> FinalizedSchemas {
        let raw_defs = self.generator.take_definitions(true);

        // Compute final key mapping for every definition in the shared generator (including nested
        // types discovered transitively by schemars that were not top-level route entries).
        let mut rename_map = self.raw_to_final_names;
        for raw_key in raw_defs.keys() {
            rename_map
                .entry(raw_key.clone())
                .or_insert_with(|| sanitize_component_name(raw_key));
        }

        let mut inlined_by_raw = self.inlined_raw_names;
        for inlined in inlined_by_raw.values_mut() {
            rewrite_refs(inlined, &rename_map, &HashMap::new(), 0);
        }

        let mut schemas = BTreeMap::new();
        for (raw_key, mut value) in raw_defs {
            let final_key = rename_map
                .get(&raw_key)
                .cloned()
                .unwrap_or_else(|| sanitize_component_name(&raw_key));
            rewrite_refs(&mut value, &rename_map, &inlined_by_raw, 0);
            schemas.insert(final_key, value);
        }

        if self.uses_problem_details {
            schemas.insert(
                PROBLEM_DETAILS_SCHEMA_NAME.to_string(),
                problem_details_schema(),
            );
        }

        // User-supplied component schemas override generated schemas with the same name.
        for (name, schema) in manual_schemas {
            schemas.insert(name.clone(), schema.clone());
        }

        FinalizedSchemas {
            schemas,
            rename_map,
            inlined_by_raw,
        }
    }
}

pub(crate) struct FinalizedSchemas {
    pub schemas: BTreeMap<String, Value>,
    pub rename_map: HashMap<String, String>,
    pub inlined_by_raw: HashMap<String, Value>,
}

impl FinalizedSchemas {
    pub fn rewrite_value(&self, value: &mut Value) {
        rewrite_refs(value, &self.rename_map, &self.inlined_by_raw, 0);
    }
}

fn rewrite_refs(
    value: &mut Value,
    rename_map: &HashMap<String, String>,
    inlined_by_raw: &HashMap<String, Value>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    match value {
        Value::Object(map) => {
            if let Some(Value::String(ref_str)) = map.get("$ref")
                && let Some(raw_name) = extract_component_ref_name_str(ref_str)
            {
                if let Some(inlined) = inlined_by_raw.get(&raw_name) {
                    let mut replacement = inlined.clone();
                    rewrite_refs(&mut replacement, rename_map, inlined_by_raw, depth + 1);
                    *value = replacement;
                    return;
                }
                let final_name = rename_map
                    .get(&raw_name)
                    .cloned()
                    .unwrap_or_else(|| sanitize_component_name(&raw_name));
                map.insert(
                    "$ref".to_string(),
                    Value::String(format!("{COMPONENT_REF_PREFIX}{final_name}")),
                );
            }
            for v in map.values_mut() {
                rewrite_refs(v, rename_map, inlined_by_raw, depth + 1);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                rewrite_refs(v, rename_map, inlined_by_raw, depth + 1);
            }
        }
        _ => {}
    }
}

fn contains_exact_ref(value: &Value, expected_ref: &str) -> bool {
    match value {
        Value::Object(map) => {
            if map.get("$ref").and_then(Value::as_str) == Some(expected_ref) {
                return true;
            }
            map.values().any(|v| contains_exact_ref(v, expected_ref))
        }
        Value::Array(arr) => arr.iter().any(|v| contains_exact_ref(v, expected_ref)),
        _ => false,
    }
}

fn extract_component_ref_name(value: &Value) -> Option<String> {
    let ref_str = value.get("$ref")?.as_str()?;
    extract_component_ref_name_str(ref_str)
}

fn extract_component_ref_name_str(ref_str: &str) -> Option<String> {
    let encoded = ref_str.strip_prefix(COMPONENT_REF_PREFIX)?;
    Some(decode_pointer_segment(encoded))
}

fn decode_pointer_segment(input: &str) -> String {
    let percent_decoded = percent_decode(input);
    percent_decoded.replace("~1", "/").replace("~0", "~")
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }

    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Computes a sensible default component name from `schema_name()` and `schema_id()`.
///
/// For non-generic types (`openapi::billing::User`), returns `schema_name()` unchanged so
/// cross-module collisions remain detectable. For generic types (`openapi::Page<openapi::UserSummary>`)
/// where `schemars` returns only the bare outer name `"Page"`, appends shortened type arguments
/// (`"Page_UserSummary"`).
fn default_component_name(schema_name: &str, schema_id: &str) -> String {
    let Some((head, generic_inner)) = split_generic_args(schema_id) else {
        return schema_name.to_string();
    };

    let bare_head = short_type_segment(head);
    if schema_name != bare_head {
        return schema_name.to_string();
    }

    let args: Vec<String> = split_top_level_commas(generic_inner)
        .into_iter()
        .map(shorten_type_expr)
        .filter(|s| !s.is_empty())
        .collect();

    if args.is_empty() {
        schema_name.to_string()
    } else {
        sanitize_component_name(&format!("{schema_name}_{}", args.join("_")))
    }
}

fn split_generic_args(type_expr: &str) -> Option<(&str, &str)> {
    let trimmed = type_expr.trim();
    let start = trimmed.find('<')?;
    let end = trimmed.rfind('>')?;
    (start < end).then_some((&trimmed[..start], &trimmed[start + 1..end]))
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_angle = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut start = 0usize;

    for (idx, ch) in input.char_indices() {
        match ch {
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            ',' if depth_angle == 0 && depth_paren == 0 && depth_bracket == 0 => {
                parts.push(input[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn shorten_type_expr(expr: &str) -> String {
    let trimmed = expr.trim();
    if let Some((head, inner)) = split_generic_args(trimmed) {
        let bare = short_type_segment(head);
        let args: Vec<String> = split_top_level_commas(inner)
            .into_iter()
            .map(shorten_type_expr)
            .filter(|s| !s.is_empty())
            .collect();
        if args.is_empty() {
            sanitize_component_name(bare)
        } else {
            sanitize_component_name(&format!("{bare}_{}", args.join("_")))
        }
    } else {
        sanitize_component_name(short_type_segment(trimmed))
    }
}

fn short_type_segment(path: &str) -> &str {
    path.trim().rsplit("::").next().unwrap_or(path).trim()
}

fn builtin_primitive_schema(type_id: TypeId) -> Option<Value> {
    if type_id == TypeId::of::<String>() || type_id == TypeId::of::<char>() {
        Some(json!({ "type": "string" }))
    } else if type_id == TypeId::of::<bool>() {
        Some(json!({ "type": "boolean" }))
    } else if type_id == TypeId::of::<i8>()
        || type_id == TypeId::of::<i16>()
        || type_id == TypeId::of::<i32>()
        || type_id == TypeId::of::<i64>()
        || type_id == TypeId::of::<i128>()
        || type_id == TypeId::of::<isize>()
    {
        Some(json!({ "type": "integer" }))
    } else if type_id == TypeId::of::<u8>()
        || type_id == TypeId::of::<u16>()
        || type_id == TypeId::of::<u32>()
        || type_id == TypeId::of::<u64>()
        || type_id == TypeId::of::<u128>()
        || type_id == TypeId::of::<usize>()
    {
        Some(json!({ "type": "integer", "minimum": 0 }))
    } else if type_id == TypeId::of::<f32>() || type_id == TypeId::of::<f64>() {
        Some(json!({ "type": "number" }))
    } else if type_id == TypeId::of::<Value>() {
        Some(json!({}))
    } else {
        None
    }
}

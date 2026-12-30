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

/// Which way a schema is used: request bodies and parameters are deserialized, responses are
/// serialized. `schemars` describes the two separately (for example, a serialized `Option<T>`
/// field is always present, possibly `null`, while a deserialized one may be left out).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Request,
    Response,
}

/// Suffix of the request-side component when a type's request and response schemas differ.
pub(crate) const INPUT_COMPONENT_SUFFIX: &str = "Input";

/// Generator and per-type state for one [`Direction`].
struct DirectionState {
    generator: SchemaGenerator,
    type_final_names: HashMap<TypeId, String>,
    raw_to_final_names: HashMap<String, String>,
    inlined_types: HashMap<TypeId, Value>,
    inlined_raw_names: HashMap<String, Value>,
}

impl DirectionState {
    fn new(direction: Direction) -> Self {
        let mut settings = SchemaSettings::draft2020_12();
        settings.definitions_path = "/components/schemas".into();
        settings.meta_schema = None;
        let settings = match direction {
            Direction::Request => settings.for_deserialize(),
            Direction::Response => settings.for_serialize(),
        };
        Self {
            generator: SchemaGenerator::new(settings),
            type_final_names: HashMap::new(),
            raw_to_final_names: HashMap::new(),
            inlined_types: HashMap::new(),
            inlined_raw_names: HashMap::new(),
        }
    }
}

/// Document-scoped `schemars` 1.x generator & `$ref` component registry.
///
/// Enforces:
/// - One `SchemaGenerator` per direction per generated OpenAPI document: request bodies and
///   parameters use the deserialize contract, responses the serialize contract
/// - Draft 2020-12 schemas routed directly to `#/components/schemas/`
/// - Fail-closed name collision checks (or `UseSchemaId` / `schema_reference_id`), shared by
///   both directions
/// - Clean rejection of recursive inline schemas
///
/// A type whose request and response schemas are equal is one component; when they differ,
/// the response keeps the name and the request side gets an `Input` suffix.
///
/// The public methods describe request-side schemas, as before the split.
pub struct OpenApiSchemaRegistry {
    request: DirectionState,
    response: DirectionState,
    conflict_policy: NameConflictPolicy,
    schema_reference_id: Option<SchemaReferenceIdFn>,
    claimed_names: HashMap<String, (TypeId, &'static str)>,
    uses_problem_details: bool,
}

impl OpenApiSchemaRegistry {
    pub fn new(
        conflict_policy: NameConflictPolicy,
        schema_reference_id: Option<SchemaReferenceIdFn>,
    ) -> Self {
        Self {
            request: DirectionState::new(Direction::Request),
            response: DirectionState::new(Direction::Response),
            conflict_policy,
            schema_reference_id,
            claimed_names: HashMap::new(),
            uses_problem_details: false,
        }
    }

    fn state(&mut self, direction: Direction) -> &mut DirectionState {
        match direction {
            Direction::Request => &mut self.request,
            Direction::Response => &mut self.response,
        }
    }

    /// Resolves a request-side schema by `TypeId`, falling back to built-in primitives or
    /// [`ProblemDetails`] when no [`OpenApiSchemaEntry`] is explicitly registered.
    pub fn resolve_schema(
        &mut self,
        type_id: TypeId,
        entries: &HashMap<TypeId, OpenApiSchemaEntry>,
    ) -> Result<Option<Value>> {
        self.resolve_schema_for(Direction::Request, type_id, entries)
    }

    pub(crate) fn resolve_schema_for(
        &mut self,
        direction: Direction,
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
            return self.register_entry_for(direction, entry).map(Some);
        }

        Ok(builtin_primitive_schema(type_id))
    }

    /// Expands a type's direct request-side JSON Schema (parameters) using the shared document
    /// generator without inserting the outer container type itself into `components.schemas`.
    pub(crate) fn expand_direct_schema(&mut self, entry: &OpenApiSchemaEntry) -> Value {
        (entry.direct_schema_fn)(&mut self.request.generator).to_value()
    }

    /// Looks up a raw request-side component definition generated so far by `$ref` string.
    pub(crate) fn lookup_raw_definition(&self, ref_str: &str) -> Option<&Value> {
        Self::lookup_in(&self.request, ref_str)
    }

    /// Whether `direction` has generated a raw component definition for `ref_str` so far.
    pub(crate) fn has_raw_definition(&self, direction: Direction, ref_str: &str) -> bool {
        let state = match direction {
            Direction::Request => &self.request,
            Direction::Response => &self.response,
        };
        Self::lookup_in(state, ref_str).is_some()
    }

    fn lookup_in<'a>(state: &'a DirectionState, ref_str: &str) -> Option<&'a Value> {
        let name = extract_component_ref_name_str(ref_str)?;
        state
            .generator
            .definitions()
            .get(&name)
            .or_else(|| state.inlined_raw_names.get(&name))
    }

    /// Marks `ProblemDetails` as used by the document so it is included in `components.schemas`.
    pub fn problem_details_ref(&mut self) -> Value {
        self.uses_problem_details = true;
        json!({
            "$ref": format!("{COMPONENT_REF_PREFIX}{PROBLEM_DETAILS_SCHEMA_NAME}")
        })
    }

    /// Generates and registers the request-side JSON Schema for an [`OpenApiSchemaEntry`].
    pub fn register_entry(&mut self, entry: &OpenApiSchemaEntry) -> Result<Value> {
        self.register_entry_for(Direction::Request, entry)
    }

    pub(crate) fn register_entry_for(
        &mut self,
        direction: Direction,
        entry: &OpenApiSchemaEntry,
    ) -> Result<Value> {
        {
            let state = self.state(direction);
            if let Some(final_name) = state.type_final_names.get(&entry.type_id) {
                return Ok(json!({
                    "$ref": format!("{COMPONENT_REF_PREFIX}{final_name}")
                }));
            }

            if let Some(inlined) = state.inlined_types.get(&entry.type_id) {
                return Ok(inlined.clone());
            }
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
            let state = self.state(direction);
            let val = (entry.direct_schema_fn)(&mut state.generator).to_value();
            return Ok(val);
        }

        match action {
            SchemaReferenceAction::Inline => {
                let state = self.state(direction);
                // Generate with the shared generator so nested named fields still register
                // into components.schemas, while checking for recursive self-$refs.
                let generated_ref = (entry.subschema_fn)(&mut state.generator).to_value();
                let Some(raw_name) = extract_component_ref_name(&generated_ref) else {
                    return Ok(generated_ref);
                };

                let def = state
                    .generator
                    .definitions_mut()
                    .remove(&raw_name)
                    .unwrap_or_else(|| (entry.direct_schema_fn)(&mut state.generator).to_value());

                let self_ref = format!("{COMPONENT_REF_PREFIX}{raw_name}");
                if contains_exact_ref(&def, &self_ref) {
                    return Err(OpenApiError::RecursiveInlineSchema {
                        name: default_name,
                        type_name: entry.rust_type_name.to_string(),
                    });
                }

                state.inlined_raw_names.insert(raw_name, def.clone());
                state.inlined_types.insert(entry.type_id, def.clone());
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

                let state = self.state(direction);
                let generated_ref = (entry.subschema_fn)(&mut state.generator).to_value();
                if let Some(raw_name) = extract_component_ref_name(&generated_ref) {
                    if raw_name != final_name {
                        state
                            .raw_to_final_names
                            .insert(raw_name, final_name.clone());
                    }
                    state
                        .type_final_names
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

    /// Finalizes `components.schemas`: finalizes each direction, merges them (one component
    /// when a type's request and response schemas are equal, `<Name>` and `<Name>Input` when
    /// they differ), inserts `ProblemDetails` if used, and overlays manual
    /// `components.schemas` overrides with precedence.
    pub(crate) fn finalize(self, manual_schemas: &BTreeMap<String, Value>) -> FinalizedSchemas {
        let request = finalize_direction(self.request);
        let response = finalize_direction(self.response);

        let mut schemas = response.schemas.clone();
        if self.uses_problem_details {
            schemas.insert(
                PROBLEM_DETAILS_SCHEMA_NAME.to_string(),
                problem_details_schema(),
            );
        }

        let input_names = split_differing_components(&request.schemas, &schemas);
        for (name, mut value) in request.schemas.clone() {
            rename_component_refs(&mut value, &input_names);
            match input_names.get(&name) {
                Some(input_name) => {
                    schemas.insert(input_name.clone(), value);
                }
                // Equal in both directions (already present), or request-only.
                None => {
                    schemas.entry(name).or_insert(value);
                }
            }
        }

        // User-supplied component schemas override generated schemas with the same name.
        for (name, schema) in manual_schemas {
            schemas.insert(name.clone(), schema.clone());
        }

        FinalizedSchemas {
            schemas,
            request,
            response,
            input_names,
        }
    }
}

/// One direction's components with final names, and how to rewrite its `$ref`s.
pub(crate) struct DirectionSchemas {
    schemas: BTreeMap<String, Value>,
    rename_map: HashMap<String, String>,
    inlined_by_raw: HashMap<String, Value>,
}

fn finalize_direction(mut state: DirectionState) -> DirectionSchemas {
    let raw_defs = state.generator.take_definitions(true);
    warn_numbered_duplicates(&raw_defs, &state.raw_to_final_names);

    // Compute final key mapping for every definition in the generator (including nested
    // types discovered transitively by schemars that were not top-level route entries).
    let mut rename_map = state.raw_to_final_names;
    for raw_key in raw_defs.keys() {
        rename_map
            .entry(raw_key.clone())
            .or_insert_with(|| sanitize_component_name(raw_key));
    }

    let mut inlined_by_raw = state.inlined_raw_names;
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

    DirectionSchemas {
        schemas,
        rename_map,
        inlined_by_raw,
    }
}

/// `schemars` numbers a nested type whose schema name is taken by another type (`Owner`,
/// `Owner2`) without telling the caller. Only top-level route types go through the conflict
/// policy, so warn about the pattern: a type really named `Owner2` next to `Owner` is
/// indistinguishable, so this is a warning, not an error.
fn warn_numbered_duplicates(
    raw_defs: &serde_json::Map<String, Value>,
    claimed: &HashMap<String, String>,
) {
    for (name, base) in numbered_duplicates(raw_defs.keys(), claimed) {
        tracing::warn!(
            component = %name,
            original = %base,
            "OpenAPI component `{name}` looks like a second type whose schema name is \
             `{base}`; name collisions of nested types are not checked. Give one of them \
             #[schemars(rename = \"...\")] if they are distinct types"
        );
    }
}

/// `(name, base)` pairs such as `("Owner2", "Owner")` where both names were generated and
/// `name` was not chosen by the registry itself (a rename or `UseSchemaId`).
fn numbered_duplicates<'a>(
    names: impl Iterator<Item = &'a String> + Clone,
    claimed: &HashMap<String, String>,
) -> Vec<(&'a str, &'a str)> {
    let all: std::collections::BTreeSet<&str> = names.clone().map(String::as_str).collect();
    names
        .filter_map(|name| {
            let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
            (base.len() != name.len()
                && !base.is_empty()
                && all.contains(base)
                && !claimed.contains_key(name))
            .then_some((name.as_str(), base))
        })
        .collect()
}

/// Request-side components whose schema differs from the response-side component of the
/// same name, mapped to their `<Name>Input` name. A component that is textually equal but
/// refers to a split component is split too, because its references end up different.
fn split_differing_components(
    request: &BTreeMap<String, Value>,
    response: &BTreeMap<String, Value>,
) -> HashMap<String, String> {
    let common: Vec<&String> = request
        .keys()
        .filter(|k| response.contains_key(*k))
        .collect();
    let mut differing: std::collections::BTreeSet<&String> = common
        .iter()
        .copied()
        .filter(|name| request[*name] != response[*name])
        .collect();

    loop {
        let before = differing.len();
        for name in &common {
            if differing.contains(name) {
                continue;
            }
            let refers_to_split = |value: &Value| {
                differing.iter().any(|split| {
                    contains_exact_ref(value, &format!("{COMPONENT_REF_PREFIX}{split}"))
                })
            };
            if refers_to_split(&request[*name]) {
                differing.insert(name);
            }
        }
        if differing.len() == before {
            break;
        }
    }

    let mut input_names = HashMap::new();
    for name in differing {
        let mut candidate = format!("{name}{INPUT_COMPONENT_SUFFIX}");
        let mut n = 2;
        while request.contains_key(&candidate)
            || response.contains_key(&candidate)
            || input_names.values().any(|v: &String| v == &candidate)
        {
            candidate = format!("{name}{INPUT_COMPONENT_SUFFIX}{n}");
            n += 1;
        }
        input_names.insert(name.clone(), candidate);
    }
    input_names
}

/// Rewrites `#/components/schemas/<old>` to `<new>` for every entry of `renames`.
fn rename_component_refs(value: &mut Value, renames: &HashMap<String, String>) {
    if renames.is_empty() {
        return;
    }
    match value {
        Value::Object(map) => {
            if let Some(Value::String(ref_str)) = map.get("$ref")
                && let Some(name) = extract_component_ref_name_str(ref_str)
                && let Some(renamed) = renames.get(&name)
            {
                map.insert(
                    "$ref".to_string(),
                    Value::String(format!("{COMPONENT_REF_PREFIX}{renamed}")),
                );
            }
            for v in map.values_mut() {
                rename_component_refs(v, renames);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                rename_component_refs(v, renames);
            }
        }
        _ => {}
    }
}

pub(crate) struct FinalizedSchemas {
    pub schemas: BTreeMap<String, Value>,
    request: DirectionSchemas,
    response: DirectionSchemas,
    input_names: HashMap<String, String>,
}

impl FinalizedSchemas {
    /// Rewrites the `$ref`s of a schema generated for `direction` to final component names.
    pub fn rewrite_value(&self, direction: Direction, value: &mut Value) {
        match direction {
            Direction::Request => {
                rewrite_refs(
                    value,
                    &self.request.rename_map,
                    &self.request.inlined_by_raw,
                    0,
                );
                rename_component_refs(value, &self.input_names);
            }
            Direction::Response => rewrite_refs(
                value,
                &self.response.rename_map,
                &self.response.inlined_by_raw,
                0,
            ),
        }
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

#[cfg(test)]
mod direction_tests {
    use super::*;

    #[test]
    fn numbered_duplicates_find_schemars_renames_only() {
        let names: Vec<String> = ["Owner", "Owner2", "Point2", "Item", "Item10", "V2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let claimed = HashMap::new();
        let found = numbered_duplicates(names.iter(), &claimed);
        // `Point2` has no `Point`, and `V2` no `V`: not reported.
        assert_eq!(found, vec![("Owner2", "Owner"), ("Item10", "Item")]);
    }

    #[test]
    fn components_that_refer_to_a_split_component_are_split_too() {
        let request = BTreeMap::from([
            (
                "Wrapper".to_string(),
                json!({"properties": {"inner": {"$ref": "#/components/schemas/Inner"}}}),
            ),
            ("Inner".to_string(), json!({"required": ["id"]})),
            ("Same".to_string(), json!({"type": "string"})),
            ("InnerInput".to_string(), json!({"type": "integer"})),
        ]);
        let response = BTreeMap::from([
            (
                "Wrapper".to_string(),
                json!({"properties": {"inner": {"$ref": "#/components/schemas/Inner"}}}),
            ),
            ("Inner".to_string(), json!({"required": ["id", "note"]})),
            ("Same".to_string(), json!({"type": "string"})),
        ]);
        let split = split_differing_components(&request, &response);
        assert_eq!(split.len(), 2, "{split:?}");
        // `InnerInput` is taken by a request-only type, so the next free name is used.
        assert_eq!(split["Inner"], "InnerInput2");
        assert_eq!(split["Wrapper"], "WrapperInput");
        assert!(!split.contains_key("Same"));
    }
}

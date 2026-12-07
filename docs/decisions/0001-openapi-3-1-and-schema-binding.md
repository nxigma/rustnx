# ADR 0001: OpenAPI 3.1 Document Generation & Route Schema Binding

- **Status:** Accepted
- **Date:** 2026-12-07

## Context

`rustnx-web` already captures route-level introspection metadata automatically when endpoints are registered:
- `FromBody<T>` records `RouteMetadata::accepts()` with `SchemaMetadata::of::<T>()` (`TypeId` and `std::any::type_name::<T>()`).
- `FromRoute<T>`, `FromQuery<T>`, and `FromHeader<T>` record `RouteMetadata::bindings()`.
- `.produces*` and `.accepts*` on `RouteHandlerBuilder` / `RouteGroup` record response and body metadata.
- `rustnx::auth` stores endpoint `AuthorizeRule` metadata for security policies.

However, Rust does not have runtime type reflection, and stable Rust does not support trait specialization to inspect whether an arbitrary `T: DeserializeOwned` also implements a schema trait inside `rustnx-web` without changing `map_*` bounds for every user. We need an OpenAPI 3.1 architecture—informed by `tsnx` ADR 0017 and ASP.NET Core `Microsoft.AspNetCore.OpenApi`—that generates accurate specs with reusable `#/components/schemas/*` components and `$ref`s while keeping `rustnx-web` decoupled, predictable, and free of breaking changes.

## Decision

### 1. Explicit Registration & `api_*` Over Derive Macros / Global Inventory (Asymmetric Reversibility)

We will **not** introduce a procedural macro or `inventory`-based global auto-registration in Phase 1:
- Explicit schema registration and handler-signature capture via `api_*` are predictable, linker-safe (unaffected by dead-code stripping of unreferenced statics), WASM-compatible, and isolated per application instance (no global registry leaking across parallel multi-app tests).
- **Reversibility:** Adding convenience derive or attribute macros later is purely additive and non-breaking—it reduces boilerplate on top of the existing API without changing any contracts. By contrast, removing a macro once users depend on it is a breaking change.

### 2. Route Binding Model (`api_*` + `SchemaRegistry` Fallback) & Silent-Failure Guardrails

We adopt a hybrid binding model in a dedicated `rustnx-openapi` crate (`rustnx::openapi`):
- **Signature-driven routes (`api_*`):** `WebApplication` and `RouteGroup` gain extension methods `api_get`, `api_post`, `api_put`, `api_patch`, `api_delete`, `api_head`, and `api_options`. Their `FromRequest` wrappers capture `schemars::JsonSchema` automatically for `FromBody<T>`, `FromQuery<T>`, `FromRoute<T>`, and `FromHeader<T>` (while passing through non-schema extractors such as `FromServices<T>`, `FromUser`, `RequestContext`, and `CancellationToken`).
- **Fallback `SchemaRegistry` for `map_*` routes:** Routes registered via `map_*` remain supported through `OpenApiOptions::register_schema::<T>()` (keyed by `TypeId`), built-in primitive schemas, and route/group extension methods.
- **Preventing silent missing schemas:** Every non-excluded route appears in the generated document. If a route references a `SchemaMetadata` whose `TypeId` has no registered schema:
  - **Default (lenient) mode:** Emits the operation with `"x-rustnx-undocumented": true` and logs a `tracing::warn!` identifying the HTTP method, route pattern, and Rust `type_name`.
  - **Strict mode (`OpenApiOptions::with_strict(true)` / `export_openapi_strict`):** Fails document generation, startup validation, or CLI/CI export with `OpenApiError::UndocumentedSchemas(Vec<...>)` listing all undocumented routes and types.
- **Future unification note:** If real-world usage shows two route styles (`map_*` vs `api_*`) cause friction, a unified `map_*` API gated carefully to uphold Cargo's additive feature rule can be evaluated separately.

### 3. Single `SchemaGenerator` per Document, OpenAPI 3.1, and `$ref` Components

- **One generator per document:** `generate_openapi_document` creates a single `schemars` 1.x `SchemaGenerator` configured for JSON Schema Draft 2020-12 (matching OpenAPI 3.1) with schema definition references routed directly to `#/components/schemas/`. All types pass through this single generator so shared `$defs` are deduplicated cleanly and no raw `$defs` or `#/$defs/` pointers leak into the output document.
- **`OpenApiSchemaRegistry` keyed by `TypeId`:** Reusing the same Rust type emits one entry in `components.schemas` and `$ref` at every usage site (including recursive types and generic instantiations such as `Page<User>`).
- **Name collision detection:** `JsonSchema::schema_name()` is not guaranteed globally unique across modules (e.g., `billing::User` vs `auth::User`), and generic name formatting must remain stable and explicit:
  - Component keys are sanitized/validated against OpenAPI's component key pattern `^[A-Za-z0-9._-]+$`.
  - **Fail-closed default:** If two distinct `TypeId`s resolve to the same component name, generation fails with `OpenApiError::SchemaNameConflict` rather than silently overwriting or appending numeric suffixes.
  - Applications can configure `NameConflictPolicy::UseSchemaId` (falling back to sanitized `schema_id()`) and/or `OpenApiOptions::schema_reference_id` (returning `Rename(name)`, `Default`, or `Inline`; inlining recursive schemas is rejected with an error).
- **Shared `ProblemDetails` & manual overrides:** Problem responses (`produces_problem`, plus auto-documented `401`/`403`/`400` responses) reference `#/components/schemas/ProblemDetails`. User-supplied schemas in `options.components.schemas` take precedence over generated schemas of the same name.

### 4. Parameter Expansion (`FromRoute`, `FromQuery`, `FromHeader`) & Documented Limitations

When expanding structured binding schemas into OpenAPI `parameters[]`:
- `Option<T>` fields map to `required: false` (with nullable wrapper unwrapped).
- `#[serde(flatten)]` merges flattened properties into the top-level parameter list.
- Serde attributes supported by `schemars` (`#[serde(rename)]`, `#[serde(rename_all)]`, `#[serde(deny_unknown_fields)]`) are reflected in generated parameter names and schemas.
- Scalars, `Vec<Scalar>` (`style: "form", explode: true`), and unit-variant enums are supported.
- **Unsupported complex parameter types fail explicitly:** Nested objects or complex tagged enums in query/route/header structs return `OpenApiError::UnsupportedParameterSchema`, aligning with `rustnx-web`'s runtime text deserialization behavior.
- `FromRoute<T>` supports scalars (`/users/:id`), tuples `(A, B)`, and structs matched against `:param` / `*rest` segments; unbound `:param` segments in the route pattern still emit `{ name, in: "path", required: true, schema: { type: "string" } }`.
- All limitations above will be documented explicitly in `docs/openapi.md`.

### 5. Per-Endpoint `.with_openapi_docs(...)` (Copy-on-Write & Path Validation)

- Request-body property overrides (such as `"variants[].sku"` examples, descriptions, or schema overrides) traverse `$ref`s using **copy-on-write** scoped to that operation so shared `components.schemas` entries are never polluted for other endpoints.
- Supplying a property path that does not exist in the target schema fails explicitly with `OpenApiError::InvalidDocOverridePath` instead of being silently ignored.

### 6. Consistent Extension API Naming (Avoiding Inherent-Method Shadowing)

`RouteHandlerBuilder` and `RouteGroup` in `rustnx-web` already define inherent `produces(status)` and `accepts::<T>(content_type)` methods. In Rust, extension trait methods with identical names would be shadowed by inherent methods. Therefore, `OpenApiRouteExt` uses unambiguous, consistent method names across both `RouteHandlerBuilder` and `RouteGroup`:
- `.accepts_json::<T>()` / `.accepts_with::<T>(content_type)`
- `.produces_json::<T>(status)` / `.produces_with::<T>(status, content_type)`
- `.with_openapi_docs(...)` / `.exclude_from_openapi()`

### 7. Public Introspection Contract Between Crates

- `rustnx-openapi` reads only public introspection APIs from `rustnx-web` (`WebApplication::endpoints()`, `EndpointInfo`, `RouteMetadata`, `RouteHandlerBuilder::register_startup_check`) and never accesses `rustnx-web` private internals, keeping both crates independently evolvable.
- Optional `auth` feature integration reads `AuthorizeRule` through a public helper exported by `rustnx-auth`.

## Testing Strategy

1. **Snapshot tests (`insta`)** over representative generated OpenAPI 3.1 JSON documents.
2. **Offline OpenAPI 3.1 meta-schema validation** in tests/CI (pinned meta-schema fixture so CI stays deterministic without network access).
3. **Targeted edge-case coverage** for:
   - Recursive types and self-referential `$ref`s.
   - Generic DTOs (e.g., `Page<User>`).
   - Cross-module component name collisions (`FailClosed`, `UseSchemaId`, and `schema_reference_id`).
   - `#[serde(flatten)]`, `#[serde(rename)]`, `#[serde(rename_all)]`, and `#[serde(deny_unknown_fields)]` in query/header/body schemas.
   - Unsupported nested query/header objects failing with explicit errors.
   - `.with_openapi_docs(...)` copy-on-write isolation and `InvalidDocOverridePath` rejection.
   - `strict` mode failing on undocumented `map_*` schemas and `export_openapi` drift detection.

## Consequences

- **Positive:** Smaller, non-duplicated OpenAPI 3.1 documents with clean `$ref`s compatible with typed client generators; compile-time safety without proc-macro magic or linker surprises; strict CI guardrails against undocumented routes and broken doc overrides.
- **Negative / Trade-offs:** Projects registering schemas via `map_*` instead of `api_*` must call `.register_schema::<T>()` or `.produces_json` / `.accepts_json`, and complex nested query objects require explicit error handling or docs rather than implicit serialization guesses.

## Phase 2 Update: Interactive Scalar UI

- **Scalar UI behind optional feature flag (`scalar` / `openapi-scalar`):** `app.map_scalar("/docs")`, `app.map_scalar_with(...)`, and `app.map_scalar_api_reference()` (default `/scalar/v1`) serve a lightweight standalone HTML page embedding `@scalar/api-reference` without adding dependencies to `rustnx-openapi` core. Mounted Scalar routes are marked excluded so custom paths such as `/docs` never pollute generated OpenAPI paths.

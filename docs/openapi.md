# OpenAPI 3.1 (`rustnx::openapi`)

`rustnx::openapi` (enable the `openapi` feature on `rustnx`) generates OpenAPI 3.1.0 documents with JSON Schema Draft 2020-12 `$ref` components directly from route metadata and typed handler extractors.

`#[derive(JsonSchema)]` defaults to looking for a direct `schemars` dependency (alternatively, annotate structs with `#[schemars(crate = "rustnx::openapi::schemars")]` if you depend only on `rustnx`).

## Setup

```rust
use http::StatusCode;
use rustnx::openapi::{
    JsonSchema, OpenApiRouteExt, OpenApiWebApplicationBuilderExt, OpenApiWebApplicationExt,
};
use rustnx::web::{FromBody, FromQuery, FromRoute, Results, WebApplication};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
struct CreateItem {
    name: String,
    price_cents: u64,
}

#[derive(Deserialize, JsonSchema)]
struct ListQuery {
    limit: Option<u32>,
    tag: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct ItemDto {
    id: u64,
    name: String,
}

let mut builder = WebApplication::builder();
builder.add_openapi(|opts| {
    opts.with_title("Catalog API")
        .with_version("1.0.0")
        .with_strict(true);
});

let mut app = builder.build();

app.api_post(
    "/items/:category",
    |FromRoute(category): FromRoute<String>, FromBody(body): FromBody<CreateItem>| async move {
        let _ = category;
        Results::created("/items/1", &ItemDto { id: 1, name: body.name })
    },
)?
.with_name("CreateItem")?
.with_summary("Create a catalog item")
.produces_json::<ItemDto>(StatusCode::CREATED)
.produces_problem(StatusCode::BAD_REQUEST);

app.api_get("/items", |FromQuery(_q): FromQuery<ListQuery>| async {
    Results::ok()
})?
.produces_json::<Vec<ItemDto>>(StatusCode::OK);

app.map_openapi("/openapi/v1.json")?;
```

Calling `app.validate()?`, `app.start_host().await?`, or `app.run(...)` refreshes all `map_openapi` endpoints after all routes have been registered and runs strict/collision validation checks.

## `api_*` vs `map_*` and Strict Mode

- `api_get`, `api_post`, `api_put`, `api_patch`, `api_delete`, `api_head`, and `api_options` on `WebApplication` and `RouteGroup` capture `JsonSchema` automatically from `FromBody<T>`, `FromQuery<T>`, `FromRoute<T>`, and `FromHeader<T>`.
- Routes registered via `map_*` stay compatible by registering their types on `OpenApiOptions::register_schema::<T>()` or calling `.accepts_json::<T>()` / `.produces_json::<T>(status)`.
- **Lenient mode (default):** Routes referencing unregistered types still appear in the spec marked with `"x-rustnx-undocumented": true` and emit a `tracing::warn!`.
- **Strict mode (`opts.with_strict(true)` / `app.export_openapi_strict(...)`):** Fails document generation, startup checks, or CI export with `OpenApiError::UndocumentedSchemas` listing every missing route and type.

## Reusable Schema Components, Name Collisions & `$ref`

- A single `schemars` 1.x generator per document routes schemas to `#/components/schemas/<Name>` so shared types (including generics and recursive types) emit once and are referenced via `$ref`.
- `ProblemDetails` is always emitted once as `#/components/schemas/ProblemDetails` when referenced by `.produces_problem(...)`, auto-documented `400` validation responses, or `401`/`403` auth responses.
- User schemas registered via `opts.with_component_schema("Name", schema)` override generated schemas with the same name.
- **Collision handling:** Two distinct Rust types sharing the same `schema_name()` (for example `billing::User` and `auth::User`) fail generation by default with `OpenApiError::SchemaNameConflict`. Switch to `NameConflictPolicy::UseSchemaId` to disambiguate via `schema_id()`, or supply `opts.with_schema_reference_id(...)` returning `SchemaReferenceAction::{Default, Rename(...), Inline}` (recursive types cannot be inlined).

## Per-Endpoint Documentation (`with_openapi_docs`)

Use `.with_openapi_docs(...)` to customize a single operation's `operationId`, `deprecated` flag, or `requestBody` description, examples, and nested property overrides:

```rust
use rustnx::openapi::{OpenApiEndpointDocs, PropertyDocs};

app.api_post("/orders", create_order)?
    .with_openapi_docs(
        OpenApiEndpointDocs::new()
            .request_body_property("variants[].sku", PropertyDocs::new().example("SKU-001")),
    );
```

- Property overrides apply **copy-on-write** along `$ref` chains within that operation so shared components in `components.schemas` are unaffected.
- Pointing to a missing property path returns `OpenApiError::InvalidDocOverridePath` rather than being ignored silently.

## Parameter Expansion Limitations

When `FromRoute<T>`, `FromQuery<T>`, and `FromHeader<T>` are expanded into OpenAPI `parameters[]`:
- `Option<T>` fields emit `required: false` with nullable schema wrappers unwrapped.
- `#[serde(flatten)]`, `#[serde(rename)]`, `#[serde(rename_all)]`, and `#[serde(deny_unknown_fields)]` are reflected from `schemars`.
- Query arrays (`Vec<T>` of scalars or unit-variant enums) emit `style: "form", explode: true`.
- `FromRoute<T>` supports scalars (`/users/:id`), tuples `(A, B)`, and structs; unbound `:param` path segments default to `string` path parameters.
- **Unsupported complex parameters:** Nested objects, nested arrays, and complex tagged enums inside `FromQuery`, `FromHeader`, or `FromRoute` fail with `OpenApiError::UnsupportedParameterSchema`, matching `rustnx::web`'s runtime text deserializer. Use `FromBody<T>` for nested payloads.

## Exporting Specs for CI Drift Detection

```rust
app.export_openapi("openapi.json")?;
// Or fail if any route schema is undocumented:
app.export_openapi_strict("openapi.json")?;
```

## Scalar UI (Optional Feature)

Enable `openapi-scalar` on `rustnx` (or `scalar` on `rustnx-openapi`) to serve a lightweight HTML page embedding Scalar UI:

```rust
use rustnx::openapi::{
    OpenApiWebApplicationExt, ScalarOptions, ScalarWebApplicationExt,
};

if app.environment().is_development() {
    app.map_openapi("/openapi/v1.json")?;
    app.map_scalar("/docs")?;

    // Or mount with custom options or at the default `/scalar/v1`:
    app.map_scalar_with(
        "/reference",
        ScalarOptions::new()
            .with_title("Catalog API Docs")
            .with_theme("moon")
            .with_openapi_url("/openapi/v1.json"),
    )?;
    app.map_scalar_api_reference()?;
}
```

Mounted Scalar routes (including custom paths such as `/docs`) are automatically excluded from the generated OpenAPI document.

See [ADR 0001](./decisions/0001-openapi-3-1-and-schema-binding.md) for architectural rationale.

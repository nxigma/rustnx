# OpenAPI 3.1

Module: `rustnx::openapi` (enable `openapi`; add `openapi-scalar` for the UI).

Canonical docs: `docs/openapi.md` and `docs/decisions/0001-openapi-3-1-and-schema-binding.md`.

RustNX generates OpenAPI 3.1.0 with JSON Schema Draft 2020-12 components and `$ref`s from route metadata and typed extractors. One `schemars` generator per document deduplicates shared, generic, and recursive types into `#/components/schemas/<Name>`.

## Setup

```rust
use http::StatusCode;
use rustnx::openapi::{
    JsonSchema, OpenApiRouteExt, OpenApiWebApplicationBuilderExt, OpenApiWebApplicationExt,
};
use rustnx::web::{FromBody, FromRoute, Results, WebApplication};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
struct CreateItem {
    name: String,
    price_cents: u64,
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

app.map_openapi("/openapi/v1.json")?;
```

- `#[derive(JsonSchema)]` defaults to a direct `schemars` dependency. If you depend only on `rustnx`, annotate `#[schemars(crate = "rustnx::openapi::schemars")]`.
- `app.validate()`, `app.start_host()`, and `app.run(...)` refresh `map_openapi` endpoints and run strict/collision checks after routes are registered.

## api_* vs map_*

- `api_get`, `api_post`, `api_put`, `api_patch`, `api_delete`, `api_head`, `api_options` (on `WebApplication` and `RouteGroup`) capture schemas automatically from `FromBody<T>`, `FromQuery<T>`, `FromRoute<T>`, and `FromHeader<T>`.
- `map_*` routes stay supported. Register types with `OpenApiOptions::register_schema::<T>()`, or override per route with `.accepts_json::<T>()` / `.produces_json::<T>(status)` / `.produces_with::<T>(status, content_type)`.
- Inherent `RouteHandlerBuilder::produces(status)` and `accepts::<T>(content_type)` are not shadowed; OpenAPI extension methods use the `*_json` / `*_with` names.

## Strict Mode and Undocumented Schemas

- Default (lenient): undocumented routes appear with `"x-rustnx-undocumented": true` and emit a `tracing::warn!`.
- Strict (`opts.with_strict(true)` or `export_openapi_strict`): generation, startup validation, or export fails with `OpenApiError::UndocumentedSchemas`.

## Components and Name Collisions

- `ProblemDetails` is emitted once as `#/components/schemas/ProblemDetails` when referenced by `.produces_problem(...)`, automatic 400 validation responses, or 401/403 auth responses.
- User schemas from `opts.with_component_schema("Name", schema)` override generated schemas of the same name.
- Two distinct types with the same `schema_name()` fail with `OpenApiError::SchemaNameConflict` by default. Use `NameConflictPolicy::UseSchemaId`, or `opts.with_schema_reference_id(...)` returning `SchemaReferenceAction::{Default, Rename(name), Inline}`. Recursive schemas cannot be inlined.

## Per-Endpoint Overrides

```rust
use rustnx::openapi::{OpenApiEndpointDocs, PropertyDocs};

app.api_post("/orders", create_order)?
    .with_openapi_docs(
        OpenApiEndpointDocs::new()
            .request_body_property("variants[].sku", PropertyDocs::new().example("SKU-001")),
    );
```

Overrides are copy-on-write for that operation; shared components are untouched. An unknown property path fails with `OpenApiError::InvalidDocOverridePath`.

## Parameter Expansion Limits

- `Option<T>` becomes `required: false`; nullable wrappers are unwrapped.
- `#[serde(flatten)]`, `#[serde(rename)]`, `#[serde(rename_all)]`, and `#[serde(deny_unknown_fields)]` are reflected.
- Query arrays emit `style: "form", explode: true`.
- `FromRoute<T>` supports scalars, tuples, and structs; unbound `:param` segments default to required `string` path parameters.
- Nested objects, nested arrays, and complex tagged enums in query/route/header binding fail with `OpenApiError::UnsupportedParameterSchema`. Use `FromBody<T>` for nested payloads.

## Export and Scalar UI

```rust
app.export_openapi("openapi.json")?;
app.export_openapi_strict("openapi.json")?;
```

With `openapi-scalar`:

```rust
use rustnx::openapi::{OpenApiWebApplicationExt, ScalarOptions, ScalarWebApplicationExt};

if app.environment().is_development() {
    app.map_openapi("/openapi/v1.json")?;
    app.map_scalar("/docs")?;

    app.map_scalar_with(
        "/reference",
        ScalarOptions::new()
            .with_title("Catalog API Docs")
            .with_theme("moon")
            .with_openapi_url("/openapi/v1.json"),
    )?;
}
```

Mounted Scalar routes are excluded from the generated document.

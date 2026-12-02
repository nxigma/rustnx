# Route Groups

`app.group(prefix)` creates a `RouteGroup` that shares a URL prefix, scoped middleware, endpoint filters, and default metadata across nested routes.

## Prefixing & Nesting

```rust
let mut api = app.group("/api");
api.use_middleware(request_logger);

let mut v1 = api.group("/v1");
v1.map_get("/users/:id", get_user)?;
```

Group paths are normalized and joined cleanly (`/api` + `/v1` + `/users/:id` -> `/api/v1/users/:id`). Middleware and endpoint filters attached to a group apply only to routes inside that group (and its nested subgroups), never to routes outside the group.

## Metadata Inheritance Rules

Groups can define default metadata inherited by all child groups and routes:

```rust
let mut api = app.group("/api");
api.with_tags(["Api"])
    .with_summary("Shared API endpoint")
    .produces_problem(StatusCode::BAD_REQUEST)
    .with_metadata("owner", "core-team");

api.map_get("/items", list_items)?
    .with_tag("Items")
    .with_summary("List catalog items");
```

- **`with_summary` / `with_description`**: Most specific value wins (`route` > `nested group` > `parent group`).
- **`with_tag` / `with_tags`**: Combined without duplicates in outer-to-inner order.
- **`produces*`**: Merged by status code using most-specific-wins deduplication.
- **`with_metadata` / `with_metadata_map` / `with_typed_metadata`**: Inherited by child groups and routes, overridable by key or `TypeId`.

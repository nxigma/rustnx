# CORS

`tsnx-web` provides Cross-Origin Resource Sharing (CORS) middleware with default/named policies, preflight short-circuiting, credentials origin reflection, and route/group overrides.

## Configuration & Registration

```rust
let mut builder = WebApplication::builder();
builder.add_cors(|cors| {
    cors.add_default_policy(|policy| {
        policy
            .with_origins(["https://app.example.com"])
            .with_methods(["GET", "POST"])
            .with_headers(["Authorization", "Content-Type"])
            .with_exposed_headers(["X-Request-Id"])
            .allow_credentials()
            .set_preflight_max_age(600);
    })
    .add_policy("PartnerOnly", |policy| {
        policy.is_origin_allowed(|origin| origin.ends_with(".partner.dev"));
    });
});

let mut app = builder.build();
app.use_cors();
```

- Preflight `OPTIONS` requests with `Access-Control-Request-Method` return `204 No Content` immediately.
- When `allow_credentials()` is enabled, `Access-Control-Allow-Origin` reflects the exact request `Origin` and appends `Vary: Origin`.

## Route & Group Overrides

- `.require_cors()` / `.require_cors_policy("PartnerOnly")` on `RouteGroup` or `RouteHandlerBuilder`
- `.disable_cors()` to exempt an endpoint or group from CORS headers

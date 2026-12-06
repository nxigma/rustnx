# Authentication & Authorization (`rustnx-auth`)

`rustnx-auth` provides two-stage Authentication (`use_authentication`) and Policy-based Authorization (`use_authorization`) with `ClaimsPrincipal`, `FromUser`, JWT Bearer, and API Key support.

## Setup

```rust
use rustnx_auth::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, FromUser, JwtBearerOptions,
};
use rustnx_web::{Results, WebApplication};

let mut builder = WebApplication::builder();
builder
    .services()
    .add_authentication()
    .add_jwt_bearer(JwtBearerOptions::with_hs256_secret(b"secret"));
builder
    .services()
    .add_authorization()
    .add_policy("CanExport", |p| {
        p.require_claim("scope", Some("export".to_string()))
    });

let mut app = builder.build();
app.use_authentication();
app.use_authorization();

app.map_get("/me", |FromUser(user): FromUser| async move {
    Results::text(http::StatusCode::OK, user.subject().unwrap_or("anon"))
})?
.require_authorization();
```

## Endpoint & Group Policies

- `require_authorization()`, `require_role("admin")`, `require_authorization_policy("CanExport")`, and `allow_anonymous()` work on both individual routes and `RouteGroup` (with child routes inheriting group rules and able to override via `allow_anonymous()`).
- Unauthenticated requests to protected routes return `401 Unauthorized` (Problem Details + `WWW-Authenticate` header). Authenticated requests failing policy or role checks return `403 Forbidden`.

# Authentication & Authorization (`rustnx::auth`)

`rustnx::auth` (enable the `auth` feature on `rustnx`) provides two-stage Authentication (`use_authentication`) and Policy-based Authorization (`use_authorization`) with `ClaimsPrincipal`, `FromUser`, JWT Bearer, and API Key support.

## Setup

```rust
use rustnx::auth::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, FromUser, JwtBearerOptions,
};
use rustnx::web::{Results, WebApplication};

let mut builder = WebApplication::builder();
builder
    .services()
    .add_authentication()
    .add_jwt_bearer(JwtBearerOptions::with_hs256_secret(
        b"replace-with-a-32-byte-or-longer-secret",
    ));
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
- Endpoints configured with authorization metadata validate at startup (`WebApplication::start_host` / `validate`) and fail closed at request time if `use_authorization()` was not registered.
- Use `set_fallback_policy(...)` on `add_authorization()` to protect all unmarked routes by default while opting out public routes with `.allow_anonymous()`.
- Unauthenticated requests to protected routes return `401 Unauthorized` (Problem Details + `WWW-Authenticate` header). Authenticated requests failing policy or role checks return `403 Forbidden`.
- `JwtBearerOptions::with_hs256_secret` / `try_with_hs256_secret` enforce a minimum secret length of 32 bytes (`MIN_HS256_SECRET_BYTES`), enable `validate_exp` and `validate_nbf` by default, and parse the `Authorization` scheme case-insensitively.
- `JwtBearerOptions::new(decoding_key, algorithm)` validates tokens signed with a supplied public/PEM key (for example `RS256` or `ES256`); `with_issuer` / `with_audience` narrow validation.
- When validating API keys in `ApiKeyOptions::new`, compare secrets using `constant_time_eq` (or fixed-length cryptographic digests) rather than `==`.

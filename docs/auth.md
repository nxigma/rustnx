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

## Authentication Lifecycle

The authentication core follows ASP.NET Core's `IAuthenticationService`:

- **Default scheme only.** `use_authentication()` runs the default authenticate scheme. Other schemes run only when asked for. To accept several schemes on a route, name them on its policy; their principals are merged in order:

  ```rust
  builder.services().add_authorization().set_default_policy(|p| {
      p.require_authenticated_user()
          .add_authentication_schemes(["Bearer", "ApiKey"])
  });
  ```

  A failing policy with schemes challenges every scheme (their `WWW-Authenticate` values are combined) or forbids through the first.
- **Choosing the default.** The default scheme is, in order of precedence: `set_default_scheme(...)`, the last scheme added with `make_default = true` (`add_jwt_bearer` does this), or else the first registered scheme. ASP.NET Core only picks a default on its own when exactly one scheme is registered; RustNX always falls back to the first one, so with several schemes and no explicit default, the first registered scheme authenticates every request. Set the default explicitly when you register more than one scheme.
- **One run per request.** Each scheme authenticates at most once per request: the middleware, policies, and `authenticate_with_scheme` share the cached result. `sign_in` / `sign_out` clear that scheme's cached result.
- **Operations.** `AuthenticationService` exposes `authenticate`, `challenge`, `forbid`, `sign_in`, and `sign_out`, each with a `*_with_scheme` variant. Defaults fall back like ASP.NET Core: forbid → challenge → default scheme, sign-out → sign-in → default scheme. Unknown or duplicate (case-insensitive) schemes fail at `build()` / `try_build()`.
- **Results.** Handlers return `AuthenticationResult::Success(AuthenticationTicket)` (`success_for(principal, scheme)` for the common case), `NoResult`, or `Fail { message, properties }` (`fail(...)` / `fail_with_properties(...)`).
- **Properties.** `AuthenticationProperties` carries `redirect_uri`, `issued_utc`, `expires_utc`, `is_persistent`, `allow_refresh`, serialized string `items`, and in-process typed `parameters` that are never serialized.
- **Challenge and forbid.** Non-browser schemes return `401` Problem Details with `WWW-Authenticate`, or `403` Problem Details. Browser schemes (`is_browser_scheme`) redirect to `login_path()` on challenge and `access_denied_path()` on forbid (defaults `/login`, `/access-denied`), with the return URL (`redirect_uri`, or the current path and query) escaped into `?ReturnUrl=`.
- **Sign-in.** `sign_in` rejects unauthenticated principals unless `set_require_authenticated_sign_in(false)`, and schemes that do not implement `sign_in` / `sign_out` (such as JWT bearer and API keys) return an error.
- **Request handlers.** A scheme that returns `true` from `handles_requests()` gets `handle_request` on every request before authentication and may answer it (used by remote schemes for their callback path).

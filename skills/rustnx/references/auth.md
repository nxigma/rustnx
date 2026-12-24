# Authentication and Authorization

Module: `rustnx::auth` (enable the `auth` feature on `rustnx`).

Canonical doc: `docs/auth.md`.

## Two-Stage Setup

Authentication identifies the caller; authorization enforces policies. Both middleware stages must be attached to the app.

```rust
use rustnx::auth::{
    AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt,
};
use rustnx::web::WebApplication;

let mut builder = WebApplication::builder();
builder
    .services()
    .add_authentication()
    .add_jwt_bearer(|o| {
        o.with_hs256_secret(b"replace-with-a-32-byte-or-longer-secret");
    });
builder
    .services()
    .add_authorization()
    .add_policy("CanExport", |policy| {
        policy.require_claim("scope", Some("export".to_string()))
    });

let mut app = builder.build();
app.use_authentication();
app.use_authorization();
```

HS256 secrets must be at least 32 bytes (`MIN_HS256_SECRET_BYTES`); a shorter one, or no key source at all, fails `build()` with a message. `validate_exp` and `validate_nbf` are on by default. The `Authorization` scheme name is matched case-insensitively.

## Protecting Endpoints and Groups

```rust
use rustnx::web::StatusCode;
use rustnx::auth::{AuthRouteGroupExt, AuthRouteHandlerBuilderExt, FromUser};
use rustnx::web::Results;

app.map_get("/me", |FromUser(user): FromUser| async move {
    Results::text(StatusCode::OK, user.subject().unwrap_or("anonymous"))
})?
.require_authorization();

app.map_get("/admin", || async { Results::text(StatusCode::OK, "admin") })?
.require_role("admin");

app.map_get("/export", || async { Results::text(StatusCode::OK, "exported") })?
.require_authorization_policy("CanExport");

let mut api = app.group("/api");
api.require_authorization();
```

- `.require_authorization()`: any authenticated identity.
- `.require_role("admin")`: role check.
- `.require_authorization_policy("CanExport")`: named policy.
- `.allow_anonymous()`: opt out a route or group, including under a fallback policy.
- Child routes inherit group rules and can override with `allow_anonymous()`.

Endpoints with authorization metadata are validated at startup. If `use_authorization()` is missing at request time, protection fails closed.

## Fallback Policy

```rust
builder
    .services()
    .add_authorization()
    .set_fallback_policy(|policy| policy.require_authenticated_user());
```

Protects every unmarked route; public routes must call `.allow_anonymous()`.

## Status Behavior

- Unauthenticated request to a protected route: `401 Unauthorized` with Problem Details and `WWW-Authenticate: Bearer`.
- Authenticated but policy/role failure: `403 Forbidden` (no `WWW-Authenticate`).
- Browser schemes redirect instead: `302` to `login_path()` (challenge) or `access_denied_path()` (forbid) with `?ReturnUrl=`.

## API Keys

```rust
use rustnx::auth::{AuthServiceCollectionExt, Claim, ClaimsPrincipal, constant_time_eq};

builder
    .services()
    .add_authentication()
    .add_api_key(|o| {
        o.with_validator(|key| async move {
            constant_time_eq(key.as_bytes(), b"expected-api-key").then(|| {
                ClaimsPrincipal::authenticated("ApiKey", vec![Claim::new("sub", "api-client")])
            })
        })
        .with_header("X-Api-Key");
    });
```

- Database-backed keys: implement `ApiKeyStore::find(id)` (return `StoredApiKey::new(hash, principal)` or `None` when unknown or revoked), register it scoped, and use `o.with_store::<S>().with_key_tag("rnx_live")`. Issue keys with `ApiKey::generate("rnx_live")` (store `id` and `hash`, show `key` once). Lookups are cached 60 s (`with_cache_ttl`); call `ApiKeyCache::invalidate(id)` from DI on revocation. Do not hand-roll hashing, prefixes, or caches.
- `with_service_validator(|key, services| ...)` gets the request's services; resolve dependencies there instead of building a `DbContext` in the validator.
- Default header is `X-Api-Key`; change with `.with_header`.
- Compare secrets with `constant_time_eq` or fixed-length cryptographic digests, never `==`.
- The validator returns `Option<ClaimsPrincipal>`; `None` rejects the request.
- Only the default scheme runs in `use_authentication()`. When JWT is the default, accept API keys on a route through its policy: `.add_authentication_schemes(["Bearer", "ApiKey"])`.

## Cookies

```rust
builder.services().add_data_protection(|o| {
    o.with_key_store(FileSystemKeyStore::new("/var/lib/myapp/keys"));
})?;
builder.services().add_authentication().add_cookie_authentication(|o| {
    o.with_cookie_name("__Host-myapp").with_login_path("/account/login");
});

// In the login endpoint, after verifying credentials:
ctx.sign_in(principal, AuthenticationProperties::new().with_persistent(true)).await?;
```

- Requires `add_data_protection`; use a persistent, shared key store in production or cookies die on restart.
- Defaults: `HttpOnly`, `Secure`, `SameSite=Lax`, 14-day lifetime with sliding renewal. `__Host-` names need `Secure`, `Path=/`, no `Domain` (checked at build).
- `ctx.sign_in` / `ctx.sign_out` (`AuthenticationContextExt`) add `Set-Cookie` to whatever response the endpoint returns.
- Large tickets are chunked (`<name>C1`, `<name>C2`, …); keep claims small anyway, every chunk rides on every request.
- `sign_in` / `sign_out` only redirect to local URLs (`is_local_url`); `ReturnUrl` is read on `login_path` / `logout_path`.
- AJAX requests (`X-Requested-With: XMLHttpRequest`) get `401` / `403` with `Location` instead of `302`.
- Re-validate users per request with `o.events.on_validate_principal(...)` (`reject_principal()` deletes the cookie).

## JWT From An Identity Provider

```rust
builder.services().add_authentication().add_jwt_bearer(|o| {
    o.with_authority("https://login.example.com/tenant")
        .with_audience("api://orders");
});
```

- Prefer `with_authority` (discovery + rotating JWKS) over pasting public keys; keys refresh on schedule and on unknown `kid`.
- Key sets require an audience and accept only asymmetric algorithms; never add `HS256` to `with_valid_algorithms`.
- Register `add_http_client(...)` to control timeouts/resilience for discovery; `with_require_https_metadata(false)` is for local development only.
- `with_save_token(true)` + `ctx.get_token("access_token")` to forward the caller's token downstream.

## Sign In With An Identity Provider (OpenID Connect)

```rust
builder.services().add_data_protection(|_| {})?;
builder.services().add_authentication()
    .add_cookie_authentication(|_| {})
    .add_openid_connect(|o| {
        o.with_authority("https://login.example.com/tenant").with_client_id("my-app")
            .with_client_secret(secret).with_save_tokens(true);
    })
    .set_default_scheme("Cookies")
    .set_default_challenge_scheme("OpenIdConnect");
```

- Cookies authenticate and keep the session; OpenID Connect only challenges. Do not make it the default authenticate scheme.
- Register `/signin-oidc` and `/signout-callback-oidc` at the provider; behind a proxy use forwarded headers.
- Log out with `sign_out_with_scheme("Cookies")` then return `sign_out_with_scheme("OpenIdConnect")` (needs `save_tokens` for `id_token_hint`).
- Use `FormPost` only over HTTPS (correlation cookie is `SameSite=None; Secure`).

## Sign In With Google, Microsoft, GitHub, Or Any OAuth Provider

```rust
builder.services().add_data_protection(|_| {})?;
builder.services().add_authentication()
    .add_cookie_authentication(|_| {})
    .add_google(|o| { o.with_client_id(id).with_client_secret(secret); })
    .add_microsoft_account(|o| { o.with_client_id(id).with_client_secret(secret); })
    .add_github(|o| { o.with_client_id(id).with_client_secret(secret); })
    .set_default_scheme("Cookies");
// start sign-in: ctx.challenge_with_scheme("Google", &AuthenticationProperties::new().with_redirect_uri("/"))
```

- Callbacks are `/signin-google`, `/signin-microsoft`, `/signin-github`; register them at the provider.
- Other providers: `add_oauth(|o| ...)` with endpoints, `with_callback_path`, and `with_claim_actions(|a| { a.map_json_key("sub", "id"); })`.
- Prefer `add_openid_connect` when the provider supports OpenID Connect and you need a verified ID token.
- Sign-out is local only (`sign_out_with_scheme("Cookies")`).

## CSRF With Cookies

```rust
builder.services().add_antiforgery(|af| {
    af.with_data_protection().bind_to_authenticated_user();
})?;
app.use_authentication();
app.use_antiforgery(); // after authentication
```

- Cookie-authenticated apps need antiforgery; `use_antiforgery()` rejects unsafe methods without a valid `X-CSRF-Token` header or `__RequestVerificationToken` form field (urlencoded or multipart).
- `bind_to_authenticated_user()` (`AntiforgeryAuthExt`) binds tokens to the user's `sub`; never bind to the auth cookie value, it changes on sliding renewal.
- `sign_in` / `sign_out` rotate the tokens; return `af.issued_tokens(&ctx)` from login/logout endpoints.
- Bearer-only API endpoints are not CSRF targets: `ignore_antiforgery()`.
- Full reference: `docs/antiforgery.md`.

## Claims

- `ClaimsPrincipal` exposes `is_authenticated`, `subject()`, and typed claim access used by `FromUser`.
- `FromUser` works on handlers and resolves the current principal; unauthenticated requests get an anonymous principal unless a route requires authorization.

## Issuing HS256 Tokens

`issue_hs256_token(secret, claims, ttl_secs)` is available from `rustnx::auth` for tests and trusted internal token minting. Do not use it to replace a real identity provider in production.

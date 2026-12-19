# Authentication & Authorization (`rustnx::auth`)

`rustnx::auth` (enable the `auth` feature on `rustnx`) provides two-stage Authentication (`use_authentication`) and Policy-based Authorization (`use_authorization`) with `ClaimsPrincipal`, `FromUser`, cookies, JWT Bearer (static keys or OpenID Connect discovery with rotating JWKS), and API Key support.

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

## JWT Bearer

`add_jwt_bearer(options)` validates `Authorization: Bearer <token>`. Choose where the signing keys come from:

| Constructor | Keys |
|---|---|
| `JwtBearerOptions::from_authority("https://login.example.com/tenant")` | OpenID Connect discovery at `{authority}/.well-known/openid-configuration`; issuer and rotating key set fetched and cached |
| `from_metadata_address(url)` | Same, with an explicit discovery URL |
| `from_jwks_uri(url)` | A rotating key set without discovery (set `with_issuer`) |
| `from_jwk_set(&set)` | A fixed JSON Web Key Set |
| `new(decoding_key, algorithm)` / `with_hs256_secret(secret)` | One fixed key |

```rust
builder.services().add_http_client(|_| {}); // optional: discovery uses it (timeouts, resilience)
builder.services().add_authentication().add_jwt_bearer(
    JwtBearerOptions::from_authority("https://login.example.com/tenant")
        .with_audience("api://orders")
        .with_save_token(true),
);
```

- **Validation.** `exp` and `nbf` (with `leeway_secs`), `iss` (the configured issuer, or the discovery document's `issuer`), and `aud`. When an issuer or audience is configured, tokens without that claim are rejected. Key sets require an audience; turn it off with `with_validate_audience(false)` only if every token from the issuer is meant for your API.
- **Algorithms.** Key sets accept only asymmetric algorithms (`RS*`, `PS*`, `ES256`, `ES384`, `EdDSA`; narrow them with `with_valid_algorithms`). A token's `alg` must be allowed and match the key type, so a published public key can never be used as an HMAC secret. Symmetric (`oct`) and encryption (`use: enc`) keys in a key set are ignored; `alg: none` is rejected.
- **Key rotation.** Keys are cached by `kid` and refreshed every 12 hours (`automatic_refresh_interval`), or sooner when the key set's `Cache-Control: max-age` says so (never below `refresh_interval`), minus up to 10% jitter. Refreshes revalidate with `If-None-Match` and keep the cached keys on `304`. A token with an unknown `kid` triggers an immediate refresh, at most once per `refresh_interval` (5 minutes), and concurrent requests share it. If the issuer is unreachable, the last keys fetched successfully keep working and the refresh is retried after `refresh_interval`; with no keys at all, requests fail with `401`.
- **HTTP.** Metadata and keys are fetched with the options' `with_http_client(...)`, else the `HttpClient` registered in DI, else a default client. Addresses must be `https` unless `with_require_https_metadata(false)` (development only). Invalid options fail at `build()`.
- **Challenges** follow RFC 6750: `401` with `WWW-Authenticate: Bearer`, plus `error="invalid_token"` and an `error_description` (for example `The token expired.`) when a token was rejected. Set `include_error_details = false` to omit the description.
- **`save_token`** stores the token in the ticket's properties; read it with `ctx.get_token("access_token").await?`. `AuthenticationProperties::store_tokens` / `get_token` / `get_tokens` use ASP.NET Core's `.Token.{name}` item layout.

### Events

```rust
JwtBearerOptions::from_authority(authority)
    .with_audience("api")
    .with_events(|events| {
        events
            // Browsers cannot set headers on WebSocket requests.
            .on_message_received(|mut ctx| async move {
                if ctx.token.is_none() {
                    ctx.token = ctx.request.query()
                        .and_then(|q| q.strip_prefix("access_token="))
                        .map(str::to_owned);
                }
                ctx
            })
            .on_token_validated(|mut ctx| async move {
                if ctx.principal.find_first("jti") == Some("revoked-id") {
                    ctx.fail("The token was revoked.");
                }
                ctx
            })
            .on_authentication_failed(|ctx| async move {
                tracing::info!(error = %ctx.error, "bearer token rejected");
                ctx
            })
            .on_challenge(|mut ctx| async move {
                ctx.error_description = None; // or ctx.handle_response(custom)
                ctx
            });
    })
```

`JwtTokenValidatedContext` exposes the principal, properties, and raw token; `JwtAuthenticationFailedContext::error` is a `JwtBearerError`; `JwtChallengeContext` exposes `error`, `error_description`, and `authentication_failure`.

## Cookie Authentication

`add_cookie_authentication` (ASP.NET Core's `AddCookie`) stores the authentication ticket in a cookie, encrypted and authenticated with [Data Protection](./data-protection.md). Register a `DataProtectionProvider` first; with a persistent, shared key store, cookies survive restarts and work across instances.

```rust
use rustnx::auth::{AuthenticationContextExt, AuthenticationProperties, Claim, ClaimsPrincipal};
use rustnx::web::{DataProtectionServiceCollectionExt, FileSystemKeyStore, RequestContext};

builder.services().add_data_protection(|o| {
    o.with_key_store(FileSystemKeyStore::new("/var/lib/myapp/keys"));
})?;
builder
    .services()
    .add_authentication()
    .add_cookie_authentication(|o| {
        o.with_cookie_name("__Host-myapp").with_login_path("/account/login");
    });

app.map_post("/account/login", |ctx: RequestContext| async move {
    // ...verify the user's credentials first...
    let user = ClaimsPrincipal::authenticated("Cookies", vec![Claim::new("sub", "u1")]);
    ctx.sign_in(user, AuthenticationProperties::new().with_persistent(true)).await?;
    Ok::<_, rustnx::web::WebError>(rustnx::web::Results::no_content())
})?;

app.map_post("/account/logout", |ctx: RequestContext| async move {
    ctx.sign_out(&AuthenticationProperties::new().with_redirect_uri("/")).await
})?;
```

- **Cookie.** Defaults: name `.RustNX.Cookies`, `Path=/`, `HttpOnly`, `Secure`, `SameSite=Lax`. A `__Host-` name requires `Secure`, `Path=/` and no `Domain`; `__Secure-` requires `Secure`; `SameSite=None` requires `Secure`. Invalid options or a missing `DataProtectionProvider` fail at `build()`.
- **Ticket.** Claims and properties are serialized and protected under a purpose chain bound to the scheme name, so a cookie from one scheme or one key ring is rejected by another. Tampered, unreadable, and expired cookies authenticate as anonymous.
- **Lifetime.** `sign_in` sets `issued_utc` (now) and `expires_utc` (now + `expire_time_span`, default 14 days) unless the properties already have them. Persistent tickets get `Max-Age` up to their expiry; others are session cookies.
- **Sliding expiration** (default on): once more than half of the lifetime has passed, an authenticated request re-issues the cookie with a fresh lifetime. `allow_refresh(false)` on a ticket or `with_sliding_expiration(false)` turns it off.
- **Writing cookies.** `sign_in` / `sign_out` add their `Set-Cookie` headers to whatever response the endpoint returns (one write per cookie, so a sign-out replaces a pending renewal). An endpoint may return the response they give back or its own.
- **Return URLs.** `sign_in` returns `302` to the properties' `redirect_uri`, or, on `login_path`, to the `ReturnUrl` query value; `sign_out` does the same with `logout_path` (default `/logout`). Only local URLs are followed (`is_local_url`: a single leading `/`, not `//` or `/\`, no control characters); anything else is dropped and the response is `200`, so a crafted `ReturnUrl` cannot turn login into an open redirect.
- **Redirects.** Unauthenticated requests to protected endpoints redirect to `login_path` (default `/login`) and forbidden ones to `access_denied_path` (default `/access-denied`), with `?ReturnUrl=`. AJAX requests (`X-Requested-With: XMLHttpRequest`) get `401` / `403` with the same `Location` instead. The configured paths must be local.
- **Chunking.** A ticket larger than `chunk_size` (default 4050 bytes per `name=value`) is split into `<name>C1`, `<name>C2`, … with the base cookie holding `chunks-N`; requests reassemble it, and a missing chunk or an implausible count reads as no cookie. Smaller cookies and sign-out expire leftover chunks. `with_chunk_size(None)` turns chunking off, after which a ticket over 4096 bytes fails `sign_in`. Every chunk is sent on every request, so keep tickets small to stay under server header limits.
- **Events** (`o.events`):
  - `on_validate_principal(|mut ctx| async move { ...; ctx })` runs for every valid cookie. Re-check the user here (security stamp, disabled account): `ctx.reject_principal()` makes the request anonymous and deletes the cookie; `ctx.replace_principal(...)` changes the user, and `ctx.set_should_renew(true)` writes it back to the cookie. `should_renew()` starts `true` when sliding expiration wants a renewal.
  - `on_signing_in(|mut ctx| async move { ...; ctx })` runs before the cookie is written and may change `principal`, `properties`, and `cookie_options`.
  - `on_redirect_to_login` / `on_redirect_to_access_denied(|ctx, location| response)` build the challenge / forbid response, for example `401` for `/api` paths.
- `AuthenticationContextExt` adds `ctx.sign_in`, `sign_out`, `challenge`, `forbid`, and `authenticate_with_scheme` (plus `*_with_scheme`) on `RequestContext`.
- `AuthenticationBuilder::add_scheme_factory` registers a custom scheme built from DI at `build()`, for handlers that need other services.

## CSRF (Antiforgery) With Cookie Authentication

Cookie-authenticated apps need antiforgery tokens: browsers attach the authentication cookie to cross-site requests. Bind tokens to the signed-in user and register the middleware after authentication:

```rust
use rustnx::auth::AntiforgeryAuthExt;

builder.services().add_antiforgery(|af| {
    af.with_data_protection().bind_to_authenticated_user();
})?;
app.use_authentication();
app.use_antiforgery();
```

A successful `sign_in` / `sign_out` rotates the antiforgery tokens (`set_rotate_antiforgery(false)` to opt out). See [Antiforgery (CSRF)](./antiforgery.md) for token formats, endpoint selection, and the full login flow.

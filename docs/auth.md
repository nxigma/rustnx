# Authentication & Authorization (`rustnx::auth`)

`rustnx::auth` (enable the `auth` feature on `rustnx`) provides two-stage Authentication (`use_authentication`) and Policy-based Authorization (`use_authorization`) with `ClaimsPrincipal`, `FromUser`, cookies, OpenID Connect and OAuth sign-in (Google, Microsoft, GitHub), JWT Bearer (static keys or OpenID Connect discovery with rotating JWKS), and API Key support. [auth-security.md](./auth-security.md) lists the threats these defend against and the regression test for each.

## Setup

```rust
use rustnx::auth::{
    AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
    AuthWebApplicationExt, FromUser,
};
use rustnx::web::{Results, WebApplication};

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
    .add_policy("CanExport", |p| {
        p.require_claim("scope", Some("export".to_string()))
    });

let mut app = builder.build();
app.use_authentication();
app.use_authorization();

app.map_get("/me", |FromUser(user): FromUser| async move {
    Results::text(rustnx::web::StatusCode::OK, user.subject().unwrap_or("anon"))
})?
.require_authorization();
```

## Endpoint & Group Policies

- `require_authorization()`, `require_role("admin")`, `require_authorization_policy("CanExport")`, and `allow_anonymous()` work on both individual routes and `RouteGroup` (with child routes inheriting group rules and able to override via `allow_anonymous()`).
- Endpoints configured with authorization metadata validate at startup (`WebApplication::start_host` / `validate`) and fail closed at request time if `use_authorization()` was not registered.
- Use `set_fallback_policy(...)` on `add_authorization()` to protect all unmarked routes by default while opting out public routes with `.allow_anonymous()`.
- Unauthenticated requests to protected routes return `401 Unauthorized` (Problem Details + `WWW-Authenticate` header). Authenticated requests failing policy or role checks return `403 Forbidden`.
- Schemes are configured with a closure on their options, like ASP.NET Core's `AddJwtBearer(options => ...)`: `add_jwt_bearer(|o| ...)`, `add_api_key(|o| ...)`, `add_cookie_authentication(|o| ...)`, `add_openid_connect(|o| ...)`. Missing required settings (a JWT key source, an API key validator) or invalid values fail at `build()` with a message naming the setting.
- `with_hs256_secret` requires at least 32 bytes (`MIN_HS256_SECRET_BYTES`); JWT validation checks `exp` and `nbf` by default and parses the `Authorization` scheme case-insensitively.
- `with_signing_key(decoding_key, algorithm)` validates tokens signed with a supplied public/PEM key (for example `RS256` or `ES256`); `with_issuer` / `with_audience` narrow validation.
- API keys: `add_api_key(|o| { o.with_store::<DbKeys>().with_key_tag("rnx_live"); })` for database-backed keys, or `with_validator(...)` for a fixed check; see [API Keys](#api-keys).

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

`add_jwt_bearer(|o| ...)` (ASP.NET Core `AddJwtBearer(options => ...)`) validates `Authorization: Bearer <token>`. Choose where the signing keys come from; without one the build fails, and the last call wins:

| Method | Keys |
|---|---|
| `with_authority("https://login.example.com/tenant")` | OpenID Connect discovery at `{authority}/.well-known/openid-configuration`; issuer and rotating key set fetched and cached (ASP.NET Core `Authority`) |
| `with_metadata_address(url)` | Same, with an explicit discovery URL (`MetadataAddress`) |
| `with_jwks_uri(url)` | A rotating key set without discovery (set `with_issuer`) |
| `with_jwk_set(&set)` | A fixed JSON Web Key Set |
| `with_signing_key(decoding_key, algorithm)` / `with_hs256_secret(secret)` | One fixed key (`IssuerSigningKey`) |

```rust
builder.services().add_http_client(|_| {}); // optional: discovery uses it (timeouts, resilience)
builder.services().add_authentication().add_jwt_bearer(|o| {
    o.with_authority("https://login.example.com/tenant")
        .with_audience("api://orders")
        .with_save_token(true);
});
```

A second JWT scheme gets its own name: `add_jwt_bearer(|o| { o.with_scheme_name("Internal").with_hs256_secret(secret); })`.

- **Validation.** `exp` and `nbf` (with `leeway_secs`), `iss` (the configured issuer, or the discovery document's `issuer`), and `aud`. When an issuer or audience is configured, tokens without that claim are rejected. Key sets require an audience; turn it off with `with_validate_audience(false)` only if every token from the issuer is meant for your API.
- **Algorithms.** Key sets accept only asymmetric algorithms (`RS*`, `PS*`, `ES256`, `ES384`, `EdDSA`; narrow them with `with_valid_algorithms`). A token's `alg` must be allowed and match the key type, so a published public key can never be used as an HMAC secret. Symmetric (`oct`) and encryption (`use: enc`) keys in a key set are ignored; `alg: none` is rejected.
- **Key rotation.** Keys are cached by `kid` and refreshed every 12 hours (`automatic_refresh_interval`), or sooner when the key set's `Cache-Control: max-age` says so (never below `refresh_interval`), minus up to 10% jitter. Refreshes revalidate with `If-None-Match` and keep the cached keys on `304`. A token with an unknown `kid` triggers an immediate refresh, at most once per `refresh_interval` (5 minutes), and concurrent requests share it. If the issuer is unreachable, the last keys fetched successfully keep working and the refresh is retried after `refresh_interval`; with no keys at all, requests fail with `401`.
- **HTTP.** Metadata and keys are fetched with the options' `with_http_client(...)`, else the `HttpClient` registered in DI, else a default client. Addresses must be `https` unless `with_require_https_metadata(false)` (development only). Invalid options fail at `build()`.
- **Challenges** follow RFC 6750: `401` with `WWW-Authenticate: Bearer`, plus `error="invalid_token"` and an `error_description` (for example `The token expired.`) when a token was rejected. Set `include_error_details = false` to omit the description.
- **`save_token`** stores the token in the ticket's properties; read it with `ctx.get_token("access_token").await?`. `AuthenticationProperties::store_tokens` / `get_token` / `get_tokens` use ASP.NET Core's `.Token.{name}` item layout.

### Events

```rust
o.with_authority(authority)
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
    });
```

`JwtTokenValidatedContext` exposes the principal, properties, and raw token; `JwtAuthenticationFailedContext::error` is a `JwtBearerError`; `JwtChallengeContext` exposes `error`, `error_description`, and `authentication_failure`.

## API Keys

For keys kept in a database, implement `ApiKeyStore` and let RustNX handle the key format, hashing, constant-time comparison, expiry, and caching:

```rust
use rustnx::auth::{ApiKey, ApiKeyStore, ApiKeyStoreFuture, StoredApiKey};

struct DbKeys(Arc<AppDb>);

impl ApiKeyStore for DbKeys {
    fn find<'a>(&'a self, id: &'a str) -> ApiKeyStoreFuture<'a> {
        Box::pin(async move {
            let row = self.0.api_keys.query()
                .filter(ApiKeyRow::ID.eq(id).and(ApiKeyRow::REVOKED_AT.is_null()))
                .first_or_default().await.map_err(|e| e.to_string())?;
            Ok(row.map(|row| StoredApiKey::new(row.hash, row.principal())))
        })
    }
}

builder.services().add_scoped(|ctx| Ok(DbKeys(ctx.get::<AppDb>()?)));
builder.services().add_authentication().add_api_key(|o| {
    o.with_store::<DbKeys>().with_key_tag("rnx_live");
});

// Issuing a key: show `key` once, store `id` and `hash`.
let generated = ApiKey::generate("rnx_live");   // rnx_live_<12 hex id>_<256-bit secret>
```

- **Key format.** A key reads `<tag>_<id>_<secret>`. The store is asked for the id only. Keys with another tag, or without an id, fail without a lookup.
- **Hashing.** Only the SHA-256 of the whole key is stored, compared in constant time. That is enough for random 256-bit secrets; a slow password hash is not needed.
- **Expiry and revocation.** `StoredApiKey::expires_at` sets an expiry. A revoked key is one `find` returns `None` for.
- **DI.** The store is resolved from the request's DI scope, so a scoped store gets the request's `DbContext` instead of building its own.
- **Caching.** Lookups are cached for 60 seconds (`with_cache_ttl`; `Duration::ZERO` turns the cache off), unknown ids included, so guessed keys cannot flood the database. Resolve `ApiKeyCache` from DI and call `invalidate(id)` when revoking a key, so it stops working at once.
- **Store errors** fail the request's authentication and are logged, and are not cached.

Without a store, `with_validator(|key| async move { ... })` validates each key itself; compare secrets with `constant_time_eq`, never `==`. `with_service_validator(|key, services| async move { ... })` does the same with the request's service provider. Configure exactly one of the three. The default header is `X-Api-Key` (`with_header`). Only the default scheme runs in `use_authentication()`: when JWT is the default, accept API keys on a route through its policy with `.add_authentication_schemes(["Bearer", "ApiKey"])`.

## OpenID Connect

`add_openid_connect(|o| ...)` (ASP.NET Core `AddOpenIdConnect`) signs users in with an external identity provider using the authorization code flow with PKCE. It is a *remote* scheme: it challenges by redirecting to the provider and never authenticates requests itself. A local scheme (cookies) keeps the session.

```rust
builder.services().add_data_protection(|o| { /* persistent key store */ })?;
builder.services().add_http_client(|_| {}); // optional: timeouts and resilience for the provider
builder
    .services()
    .add_authentication()
    .add_cookie_authentication(|_| {})
    .add_openid_connect(|o| {
        o.with_authority("https://login.example.com/tenant")
            .with_client_id("my-app")
            .with_client_secret(std::env::var("OIDC_CLIENT_SECRET")?)
            .with_scope("email")
            .with_save_tokens(true);
    })
    .set_default_scheme("Cookies")
    .set_default_challenge_scheme("OpenIdConnect");

app.use_authentication(); // answers /signin-oidc and /signout-callback-oidc
app.use_authorization();  // unauthenticated → redirect to the provider
```

Register `{scheme}://{host}/signin-oidc` and `/signout-callback-oidc` as redirect URIs at the provider (behind a proxy, `use_forwarded_headers` makes the scheme and host right).

- **Challenge.** Redirects to the discovered `authorization_endpoint` with `response_type=code`, the scopes (`openid profile` by default), a random `nonce`, a PKCE `S256` challenge, and `state`. `state` carries the `AuthenticationProperties` (return URL, nonce, PKCE verifier) protected with Data Protection. An HttpOnly correlation cookie (`.RustNX.Correlation.{scheme}.{id}`, scoped to the callback path, 15 minutes) ties the round trip to this browser.
- **Callback (`callback_path`, default `/signin-oidc`).** Verifies `state` and the correlation cookie, which is deleted so a callback works once. That stops login CSRF and replay. It then exchanges the code at the `token_endpoint` (with `code_verifier`), validates the ID token (signature against the provider's rotating JWKS, or the client secret for `HS256`/`HS384`/`HS512` tokens per OpenID Connect Core §10.1, issuer, `aud` = client id, `azp`, lifetime with 5 minutes of clock skew, and `nonce`), signs the user in with `sign_in_scheme` (default: the default sign-in scheme), and redirects to the return URL. Protocol claims (`nonce`, `aud`, `iss`, `exp`, ...) are removed; arrays such as `amr` become one claim per value. `with_user_info(true)` adds claims from the `userinfo_endpoint` after checking its `sub`.
- **Client authentication** at the token endpoint (`ClientAuthenticationMethod`):
  - `Auto` (default): `private_key_jwt` when a client assertion key is set; otherwise `client_secret_post`, unless discovery's `token_endpoint_auth_methods_supported` lists only `client_secret_basic`.
  - `ClientSecretPost` / `ClientSecretBasic`: the secret in the body, or in `Authorization: Basic`. Basic credentials are form-encoded before Base64 (RFC 6749 §2.3.1), so secrets containing `:` or `+` work.
  - `ClientSecretJwt`: a short-lived JWT (`iss` = `sub` = client id, `aud` = token endpoint, random `jti`, 5 minutes) signed HS256 with the secret; the secret itself is never sent.
  - `PrivateKeyJwt`: the same assertion signed with the app's private key, so no shared secret exists. Register the public key (or a JWKS URL) with the provider:

    ```rust
    let key = EncodingKey::from_ec_pem(&std::fs::read("client-key.pem")?)?;
    o.with_client_id("my-app")
        .with_client_assertion_key(ClientAssertionKey::new(key, Algorithm::ES256, Some("key-1".into())));
    ```

  Public clients (no secret, no key) send no credentials and rely on PKCE. A method whose credential is missing, or an HMAC assertion key, fails the build.
- **HMAC ID tokens** are accepted only when a `client_secret` is configured, and are verified with that secret. Public clients accept asymmetric algorithms only, and `oct` keys published in the JWKS are always ignored.
- **Response mode.** `Query` (default) works with `SameSite=Lax`. `with_response_mode(OpenIdConnectResponseMode::FormPost)` makes the provider POST the response; the correlation cookie is then `SameSite=None; Secure`, so serve the app over HTTPS.
- **Failures** (invalid state, correlation, provider errors, token or ID token problems) answer `400` Problem Details, or whatever `on_remote_failure` returns. With `with_access_denied_path("/denied")`, `error=access_denied` (the user declined) redirects there with the return URL.
- **Tokens.** `with_save_tokens(true)` stores `id_token`, `access_token`, `refresh_token`, `token_type`, and `expires_at` in the cookie ticket; read them with `ctx.get_token("access_token").await?`. They make the cookie larger; chunking handles that.
- **Sign-out.** Sign out of the cookie scheme, then of the OpenID Connect scheme, and return its response: it redirects to the provider's `end_session_endpoint` with `id_token_hint` (needs `save_tokens`), `client_id`, `post_logout_redirect_uri`, and `state`. The provider returns to `/signout-callback-oidc`, which continues to the return URL (or `signed_out_redirect_uri`, default `/`).

```rust
app.map_post("/logout", |ctx: RequestContext| async move {
    let properties = AuthenticationProperties::new().with_redirect_uri("/");
    ctx.sign_out_with_scheme("Cookies", &properties).await?;
    ctx.sign_out_with_scheme("OpenIdConnect", &properties).await
})?;
```

- **Return URLs** after sign-in and sign-out must be local (`/path`); absolute URLs fall back to `/` (or `signed_out_redirect_uri`), so passing a user-supplied `returnUrl` cannot become an open redirect.
- **Events.** `on_redirect_to_identity_provider` (add `prompt`, `login_hint`, `acr_values` with `set_parameter`, or answer API calls with `401` via `handle_response`), `on_redirect_to_identity_provider_for_sign_out`, `on_token_validated` (edit the principal or `fail(...)` to refuse a user), and `on_remote_failure`.
- **Validation at build.** `client_id`, an `authority` or `metadata_address`, the `openid` scope, local callback paths, a `DataProtectionProvider`, and `https` metadata (unless `with_require_https_metadata(false)` for development) are required. A public client without `client_secret` must keep PKCE on.

## OAuth And Social Sign-In

For providers that are not OpenID Connect, or when you only need their API's user profile, use the OAuth 2.0 handler (ASP.NET Core `AddOAuth`) or a preset: `add_google` (`AddGoogle`), `add_microsoft_account` (`AddMicrosoftAccount`), and `add_github` (the `AddGitHub` community provider). Like OpenID Connect it is a remote scheme: cookies keep the session.

```rust
builder.services().add_data_protection(|o| { /* persistent key store */ })?;
builder
    .services()
    .add_authentication()
    .add_cookie_authentication(|_| {})
    .add_google(|o| {
        o.with_client_id(std::env::var("GOOGLE_CLIENT_ID")?)
            .with_client_secret(std::env::var("GOOGLE_CLIENT_SECRET")?);
    })
    .add_github(|o| {
        o.with_client_id(github_id).with_client_secret(github_secret);
    })
    .set_default_scheme("Cookies");

// "Sign in with ..." buttons link here.
app.map_get("/login/{provider}", |ctx: RequestContext| async move {
    let provider = ctx.path().trim_start_matches("/login/").to_string();
    let properties = AuthenticationProperties::new().with_redirect_uri("/");
    ctx.challenge_with_scheme(&provider, &properties).await
})?;
```

| Preset | Scheme | Callback | Scopes | Claims |
|---|---|---|---|---|
| `add_google` | `Google` | `/signin-google` | `openid profile email` | `sub`, `name`, `given_name`, `family_name`, `email`, `email_verified`, `picture` |
| `add_microsoft_account` | `Microsoft` | `/signin-microsoft` | Graph `User.Read` | `sub` (Graph id), `name`, `given_name`, `family_name`, `email` (`mail`, else `userPrincipalName`) |
| `add_github` | `GitHub` | `/signin-github` | `read:user user:email` | `sub` (numeric id), `name` (else the login), `preferred_username`, `email`, `picture`, `urn:github:url` |

Register `{scheme}://{host}{callback}` with the provider. Microsoft defaults to the `common` tenant; `with_microsoft_tenant("organizations" | "consumers" | tenant id or domain)` changes it. GitHub hides private emails from the profile, so the primary *verified* address is read from `/user/emails`.

- **Generic providers.** `add_oauth(|o| ...)` needs `with_client_id`, `with_authorization_endpoint`, `with_token_endpoint`, and `with_callback_path`; add `with_user_information_endpoint` and claim actions to turn the user JSON into claims:

  ```rust
  .add_oauth(|o| {
      o.with_scheme_name("Corp")
          .with_client_id("app").with_client_secret(secret)
          .with_authorization_endpoint("https://id.corp.test/authorize")
          .with_token_endpoint("https://id.corp.test/token")
          .with_user_information_endpoint("https://id.corp.test/me")
          .with_callback_path("/signin-corp")
          .with_claim_actions(|a| {
              a.map_json_key("sub", "user_id")
                  .map_json_sub_key("name", "profile", "display")
                  .map_custom_json("email", |user| user["emails"][0].as_str().map(str::to_owned));
          });
  })
  ```

  `map_all()` maps every top-level key; `delete_claim` removes a preset's mapping. Numbers and booleans become text, arrays one claim per element.
- **Security** is the same as OpenID Connect: PKCE `S256` (on by default; `with_pkce(false)` only for providers that reject it and only with a client secret), `state` protected with Data Protection, a single-use correlation cookie per sign-in, and local-only return URLs. There is no ID token: the identity is what the user endpoint returns for the access token, so trust only providers you registered.
- **Client authentication** uses the same `ClientAuthenticationMethod` (default `client_secret_post`; `ClientSecretBasic`, `ClientSecretJwt`, `PrivateKeyJwt`). Token errors are reported even when the provider answers `200` with an `error` field (GitHub).
- **Events.** `on_redirect_to_authorization_endpoint` (add `prompt`, `login_hint`, or answer API calls with `401`), `on_creating_ticket` (has the tokens, the user JSON, and `http_client` to call the provider's API; edit the principal or `fail(...)`), and `on_remote_failure`. `with_authorization_parameter("access_type", "offline")` adds a fixed parameter.
- **Tokens and failures** work as in OpenID Connect: `with_save_tokens(true)` stores `access_token`, `refresh_token`, `token_type`, and `expires_at`; failures answer `400` Problem Details unless `on_remote_failure` handles them; `with_access_denied_path` handles a declined consent. OAuth has no federated sign-out: sign out of the cookie scheme only.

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

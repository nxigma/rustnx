# Antiforgery (CSRF)

Browsers attach cookies to cross-site requests, so a page on another site can make a signed-in user's browser submit a form to your app. Antiforgery tokens stop that: every unsafe request must carry a request token that only your own pages could have read. RustNX follows ASP.NET Core's double-submit design: an antiforgery **cookie** plus a **request token** derived from it, sent in a header or form field.

You need antiforgery when requests are authenticated by something the browser sends on its own: [cookie authentication](./auth.md#cookie-authentication), or any session cookie. APIs authenticated only by a bearer token or API key are not exposed to CSRF.

## Setup

```rust
use rustnx::web::{Antiforgery, FromServices, RequestContext, Results, WebApplication};

let mut builder = WebApplication::builder();
builder.add_antiforgery(|af| {
    af.with_secret(std::env::var("ANTIFORGERY_KEY")?.into_bytes()); // 32+ bytes
});

let mut app = builder.build();
app.use_antiforgery();

// Hand the client a token pair: the cookie is set on the response, the request
// token is returned in the body.
app.map_get("/antiforgery", |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
    Results::json(rustnx::web::StatusCode::OK, &af.get_and_store_tokens(&ctx)?)
})?;
```

`get_and_store_tokens` returns an `AntiforgeryTokenSet`:

```json
{ "request_token": "…", "header_name": "X-CSRF-Token", "form_field_name": "__RequestVerificationToken" }
```

and schedules the antiforgery cookie plus `Cache-Control: no-store` / `Pragma: no-cache` on the response. A request that already carries a valid antiforgery cookie keeps it.

`services().add_antiforgery(|af| ...)` registers the same services on a `ServiceCollection`; it returns an error for invalid options.

## Sending The Request Token

On every `POST`, `PUT`, `PATCH`, or `DELETE`, send the antiforgery cookie (the browser does this) and the request token in one of:

- the `X-CSRF-Token` header (`with_header_name` to rename), the usual choice for `fetch` / SPA clients;
- an `application/x-www-form-urlencoded` field named `__RequestVerificationToken` (`with_form_field_name`);
- a `multipart/form-data` field with that name. File parts (with a `filename`) are not tokens.

A form that repeats the token field is rejected. A failed check returns `403` Problem Details with `code: "antiforgery.invalid"`.

## Choosing Which Endpoints Are Checked

`use_antiforgery()` checks every unsafe request by default. `GET`, `HEAD`, `OPTIONS`, and `TRACE` are never checked, so keep them free of side effects.

```rust
app.map_post("/webhooks/stripe", handler)?.ignore_antiforgery(); // signed by the sender instead
app.map_post("/api/orders", handler)?.ignore_antiforgery();      // bearer-token API
```

- `ignore_antiforgery()` / `require_antiforgery()` work on routes and route groups.
- `with_enforce_by_default(false)` flips the default: only endpoints marked `require_antiforgery()` are checked.
- Without the global middleware, add `AntiforgeryFilter` to specific routes or groups with `add_endpoint_filter_service::<AntiforgeryFilter>()`.

## Token Formats

| | HMAC (default) | Data Protection |
|---|---|---|
| Enable | `with_secret(key)` (32+ bytes) | `with_data_protection()` + `add_data_protection(...)` |
| Cookie token | random 32 bytes, hex | random 32 bytes, encrypted |
| Request token | HMAC-SHA256 of cookie token + binding | encrypted cookie secret + binding |
| Keys | one secret you manage | the Data Protection key ring, rotated automatically |
| Same cookie, new request token | identical | different every time |

```rust
builder.services().add_data_protection(|o| {
    o.with_key_store(FileSystemKeyStore::new("/var/lib/myapp/keys"));
})?;
builder.services().add_antiforgery(|af| {
    af.with_data_protection();
})?;
```

With Data Protection no antiforgery secret is needed, and the build fails if no `DataProtectionProvider` is registered. Instances that should accept each other's tokens must share the key ring (see [Data Protection](./data-protection.md)); with the HMAC format they must share the secret.

## Binding Tokens To A User Or Session

Unbound tokens prove only that the request came from a page that could read your responses. Binding also ties them to who is signed in, so a token leaked or planted for one user is useless for another.

- **Authenticated user** (with `rustnx::auth`): `bind_to_authenticated_user()` from `AntiforgeryAuthExt`. See [below](#with-cookie-authentication).
- **A session cookie**: `with_session_cookie("session-id")` binds to that cookie's value. Use it for your own opaque session ids, never for the cookie authentication cookie, whose value changes on every sliding renewal.
- **Anything else**: `with_session_resolver(|ctx| Some(...))` returns the binding for a request.

When the binding changes (sign-in, sign-out, a new session), issue new tokens. `get_and_store_tokens_with(&ctx, options)` takes `AntiforgeryTokenOptions`: `rotate: true` forces a new cookie token, and `session_token: Some(value)` signs for a binding other than the current request's (`Some(None)` for anonymous).

Within one request, the first call issues the tokens and later calls without `rotate` or an override return the same set. `Antiforgery::issued_tokens(&ctx)` reads them. Only one antiforgery cookie is written, and it always matches the returned request token.

## With Cookie Authentication

```rust
use rustnx::auth::{AntiforgeryAuthExt, AuthenticationContextExt, AuthServiceCollectionExt};

builder.services().add_data_protection(|o| { /* persistent key store */ })?;
builder.services().add_authentication().add_cookie_authentication(|_| {});
builder.services().add_antiforgery(|af| {
    af.with_data_protection().bind_to_authenticated_user();
})?;

app.use_authentication();
app.use_antiforgery();   // after use_authentication, so the user is known
app.use_authorization();

// Login is protected too: it needs the anonymous token (stops login CSRF).
app.map_post("/account/login", |FromServices(af): FromServices<Antiforgery>, ctx: RequestContext| async move {
    // ...verify credentials...
    ctx.sign_in(user, AuthenticationProperties::new()).await?;
    // sign_in rotated the tokens for the signed-in user; give the new ones to the client.
    Results::json(rustnx::web::StatusCode::OK, &af.issued_tokens(&ctx))
})?;
```

- **Binding.** `bind_to_authenticated_user()` binds tokens to `antiforgery_user_binding(user)`: the authentication type plus the `sub` claim (or `nameidentifier` / `upn`), or every claim when there is no identifier. Anonymous requests bind to nothing. Renaming a user or renewing their cookie keeps tokens valid; a different user, or signing out, does not.
- **Rotation.** A successful `sign_in` / `sign_out` issues a fresh antiforgery cookie and request token for the new user (or for an anonymous one). A token captured before login cannot be replayed after it, and a signed-in token dies at logout. Read the new tokens with `issued_tokens(&ctx)` or `get_and_store_tokens(&ctx)` in the same request. Turn rotation off with `add_authentication().set_rotate_antiforgery(false)`.
- **Order matters.** If `use_antiforgery()` runs before `use_authentication()`, tokens issued to a signed-in user are validated as anonymous and rejected (it fails closed).

## Cookie Attributes

The antiforgery cookie is `Path=/`, `HttpOnly` (`with_http_only`), `SameSite=Strict` (`with_same_site`), and `Secure` on HTTPS. On HTTPS its name gets the `__Host-` prefix (`with_host_prefix_on_https(false)` to disable), so a subdomain cannot overwrite it. Rename it with `with_cookie_name` (default `RustNX.Antiforgery`).

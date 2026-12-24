# rustnx-auth

Authentication and policy-based authorization for RustNX: `ClaimsPrincipal`, cookie tickets with Data Protection, JWT Bearer with JWKS discovery and key rotation, OpenID Connect, OAuth (Google, Microsoft, GitHub), API keys (including keys stored in a database), CSRF protection, and per-plan rate limits.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Most applications use it through the [`rustnx`](https://crates.io/crates/rustnx) facade with the `auth` feature.

## Install

```toml
[dependencies]
rustnx-web = "0.15"
rustnx-auth = "0.15"
```

## Example

```rust,no_run
use rustnx_auth::{
    AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt, FromUser,
};
use rustnx_web::{Results, StatusCode, WebApplication};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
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
        .add_policy("CanExport", |p| p.require_claim("scope", Some("export".to_string())));

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    app.map_get("/me", |FromUser(user): FromUser| async move {
        Results::text(StatusCode::OK, user.subject().unwrap_or("anonymous").to_string())
    })?
    .require_authorization();

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
```

## What it covers

- **Schemes:** cookies, JWT Bearer (static keys or OpenID Connect discovery with rotating JWKS), OpenID Connect and OAuth sign-in, and API keys: a validator function, or an `ApiKeyStore` with hashed keys, a cache, and revocation.
- **Authorization:** policies with requirements, roles, and claims, a fallback policy, and `allow_anonymous`, on endpoints and route groups.
- **Rate limits per plan:** `RateLimitPolicy::per_claim("plan")` through `ClaimRateLimitExt`.
- **Fails closed:** missing keys, short secrets, and misconfigured schemes fail when the application is built; protected endpoints without `use_authorization()` are refused.

Feature `tls` (default) enables HTTPS for discovery and JWKS downloads.

## Documentation

- [Authentication and authorization](https://github.com/nxigma/rustnx/blob/main/docs/auth.md)
- [Security model](https://github.com/nxigma/rustnx/blob/main/docs/auth-security.md)
- [CSRF (antiforgery)](https://github.com/nxigma/rustnx/blob/main/docs/antiforgery.md)
- [Data Protection](https://github.com/nxigma/rustnx/blob/main/docs/data-protection.md)
- [Rate limits per plan](https://github.com/nxigma/rustnx/blob/main/docs/rate-limiting.md#limits-per-plan)
- [API reference](https://docs.rs/rustnx-auth)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT

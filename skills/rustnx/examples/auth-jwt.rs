use http::StatusCode;
use rustnx::auth::{
    AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt, FromUser,
    JwtBearerOptions,
};
use rustnx::web::{Results, WebApplication};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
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
        .add_policy("CanExport", |policy| {
            policy.require_claim("scope", Some("export".to_string()))
        });

    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();

    app.map_get("/me", |FromUser(user): FromUser| async move {
        Results::text(
            StatusCode::OK,
            user.subject().unwrap_or("anonymous").to_string(),
        )
    })?
    .require_authorization();

    app.map_get("/admin", || async { Results::text(StatusCode::OK, "admin") })?
        .require_role("admin");

    app.map_get("/export", || async { Results::text(StatusCode::OK, "export") })?
        .require_authorization_policy("CanExport");

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}

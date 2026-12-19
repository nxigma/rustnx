use std::sync::Arc;

use rustnx::web::StatusCode;
use rustnx::web::{
    MiddlewareService, Next, RequestContext, Results, WebApplication, router::BoxFuture,
};

struct TenantResolver;

impl TenantResolver {
    fn normalize(&self, value: &str) -> String {
        value.trim().to_ascii_lowercase()
    }
}

struct TenantMiddleware {
    resolver: Arc<TenantResolver>,
}

impl MiddlewareService for TenantMiddleware {
    fn invoke(&self, context: RequestContext, next: Next) -> BoxFuture {
        let resolver = Arc::clone(&self.resolver);
        Box::pin(async move {
            if let Some(tenant) = context.header("x-tenant-id") {
                context.insert_item("tenant", resolver.normalize(tenant));
            }
            next.run(context).await
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder.services().add_scoped(|_| {
        Ok(TenantMiddleware {
            resolver: Arc::new(TenantResolver),
        })
    });

    let mut app = builder.build();
    app.use_service_middleware::<TenantMiddleware>();

    app.map_get("/tenant", |context: RequestContext| async move {
        let tenant = context
            .get_item::<String>("tenant")
            .map(|value| (*value).clone())
            .unwrap_or_else(|| "none".to_string());
        Results::text(StatusCode::OK, tenant)
    })?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}

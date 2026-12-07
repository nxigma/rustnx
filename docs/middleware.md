# Middleware

Middleware components form an onion pipeline around routing and endpoint execution. Global middleware runs in registration order for every incoming request, including `404 Not Found` and `405 Method Not Allowed`.

## Closure Middleware (`use_middleware`)

```rust
app.use_middleware(|context, next| async move {
    println!("--> {} {}", context.method(), context.path());
    let response = next.run(context).await?;
    Ok(response)
});
```

Middleware can short-circuit the pipeline by returning a `WebResponse` directly without calling `next.run(context)`, or inspect and modify the `WebResponse` returned by `next`.

## DI-Resolved Scoped Middleware (`MiddlewareService`)

Middleware with scoped or singleton DI dependencies can implement `MiddlewareService`:

```rust
use std::sync::Arc;
use rustnx::web::{MiddlewareService, Next, RequestContext, router::BoxFuture};

struct TenantMiddleware {
    resolver: Arc<TenantResolver>,
}

impl MiddlewareService for TenantMiddleware {
    fn invoke(&self, context: RequestContext, next: Next) -> BoxFuture {
        let resolver = self.resolver.clone();
        Box::pin(async move {
            if let Some(tenant) = context.header("x-tenant-id") {
                context.insert_item("tenant", resolver.normalize(tenant));
            }
            next.run(context).await
        })
    }
}

// Register in DI and attach to the pipeline:
builder.services().add_scoped(|ctx| {
    Ok(TenantMiddleware {
        resolver: ctx.get::<TenantResolver>()?,
    })
});

let mut app = builder.build();
app.use_service_middleware::<TenantMiddleware>();
```

Both `use_middleware` and `use_service_middleware::<M>()` are also available on `RouteGroup` to scope middleware to a route subtree.

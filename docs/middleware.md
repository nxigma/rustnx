# Middleware

Middleware components form an onion pipeline around routing and endpoint execution. Global middleware runs in registration order for every incoming request, including `404 Not Found` and `405 Method Not Allowed`.

### Errors and the Final Status

Routing failures (`404`, `405`), rejected bodies, and handler errors travel back through the pipeline as `Err(WebError)`; they become responses only after the outermost middleware returns, through the exception handlers (which may choose any status). Middleware that needs the status that is actually sent, such as logging, metrics, or response headers, should register `context.on_starting(|response| ...)`: the hook runs on the final response, error responses included. `use_http_logging`, `use_telemetry`, and `use_cors` work this way.

A request body over the size limit (`413`), too slow (`408`), or unreadable (`400`) is rejected before the endpoint, but the middleware still runs, so the error response gets CORS headers, logs, metrics, and trace headers. In that case `context.is_body_rejected()` is `true`, `context.body()` is empty, and the endpoint is never called: middleware that reads the body should pass such requests on unchanged (`use_antiforgery` does).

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

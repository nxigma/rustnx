# Endpoint Filters

Endpoint filters execute **only when a route matches** and **after declarative `From*` arguments have been bound**.

## Closure Filters & Argument Mutation

`EndpointFilterContext` provides access to `&RequestContext` as well as typed inspection (`argument::<T>(index)`) and in-place mutation (`argument_mut::<T>(index)`) of extracted handler arguments:

```rust
use rustnx::web::FromBody;

app.map_post("/products", create_product)?
    .add_endpoint_filter(|mut ctx, next| async move {
        if let Some(body) = ctx.argument_mut::<FromBody<CreateProduct>>(0) {
            body.0.name = body.0.name.trim().to_string();
        }
        next.run(ctx).await
    });
```

Filters can also short-circuit execution by returning `Ok(Results::status(StatusCode::FORBIDDEN))` without calling `next.run(ctx)`.

## Trait & DI-Resolved Filters

Implement `EndpointFilter` for reusable or DI-backed filters:

```rust
use rustnx::web::{EndpointFilter, EndpointFilterContext, FilterFuture, FilterNext};

struct AuditFilter {
    logger: std::sync::Arc<AuditLogger>,
}

impl EndpointFilter for AuditFilter {
    fn invoke(&self, context: EndpointFilterContext, next: FilterNext) -> FilterFuture {
        let logger = self.logger.clone();
        Box::pin(async move {
            logger.record(context.context().path());
            next.run(context).await
        })
    }
}

// Register on a RouteGroup or RouteHandlerBuilder:
let mut api = app.group("/api");
api.add_endpoint_filter_service::<AuditFilter>();
```

## Execution Order

When filters are attached at multiple hierarchy levels, they execute in outer-to-inner FIFO order:
1. Parent `RouteGroup` filters
2. Nested `RouteGroup` filters
3. Route-level `RouteHandlerBuilder` filters
4. Terminal endpoint handler

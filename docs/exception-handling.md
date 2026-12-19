# Exception Handling & Problem Details

`rustnx::web` provides a centralized error boundary, panic protection, and RFC 9457 Problem Details customization.

## Custom Domain Errors & `ExceptionHandler` Chain

Application and domain errors can be wrapped via `WebError::custom(err)` and handled by a FIFO chain of `ExceptionHandler` implementations:

```rust
use rustnx::web::StatusCode;
use rustnx::web::{
    ExceptionHandler, ExceptionHandlerFuture, ProblemDetails, RequestContext, Results,
    WebApplication, WebError, WebResponse,
};

#[derive(Debug, thiserror::Error)]
#[error("warehouse {0} already exists")]
struct WarehouseConflict(String);

struct WarehouseExceptionHandler;

impl ExceptionHandler for WarehouseExceptionHandler {
    fn try_handle<'a>(
        &'a self,
        _context: &'a RequestContext,
        error: &'a WebError,
    ) -> ExceptionHandlerFuture<'a> {
        Box::pin(async move {
            let Some(conflict) = error.downcast_ref::<WarehouseConflict>() else {
                return Ok(None); // Delegate to the next ExceptionHandler
            };

            let problem = ProblemDetails::new(StatusCode::CONFLICT, "Warehouse Conflict")
                .with_detail(conflict.to_string());
            Ok(Some(Results::problem_details(problem)))
        })
    }
}

let mut builder = WebApplication::builder();
builder.services().add_scoped(|_| Ok(WarehouseExceptionHandler));
builder.add_exception_handler::<WarehouseExceptionHandler>();
```

## Panic Guard & Production Detail Masking

- Unhandled panics inside handlers, filters, or middleware are caught via `catch_unwind` and converted to `500 Internal Server Error` Problem Details without terminating the server worker.
- `ExceptionHandlerOptions::include_details` defaults to `false` (enabled automatically only when `HostEnvironment::is_development()` is true), and fallback 500 errors are logged with `tracing::error!`. You can override it explicitly via `builder.configure_exception_handler`:

```rust
builder.configure_exception_handler(|opts| {
    opts.include_details = false; // Emits "An unexpected internal error occurred."
});
```

- Request timeouts (`503 Service Unavailable`) are protected by the cancellation boundary and cannot be swallowed by custom `ExceptionHandler` implementations.

## Global `ProblemDetails` Customization

Enrich all framework-generated RFC 9457 responses (`400`, `404`, `405`, `413`, `415`, `500`, `503`) using `add_problem_details`:

```rust
builder.add_problem_details(|opts| {
    opts.customize(|ctx, problem| {
        problem.instance = Some(ctx.path().to_string());
        problem.set_extension("traceId", ctx.trace_identifier());
    });
});
```

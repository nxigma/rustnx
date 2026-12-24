use std::sync::Arc;
use std::time::Instant;

use crate::context::RequestContext;
use crate::middleware::{Middleware, Next, boxed_middleware};

/// Options controlling HTTP request logging middleware.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HttpLoggingOptions {
    /// Include query string in logged request target when `true`.
    pub include_query: bool,
    /// Request paths skipped from logging (e.g. `["/health"]`).
    pub skip_paths: Vec<String>,
}

impl Default for HttpLoggingOptions {
    fn default() -> Self {
        Self {
            include_query: true,
            skip_paths: Vec::new(),
        }
    }
}

/// Creates a middleware that logs HTTP method, path, status code, and latency via `tracing`.
pub fn http_logging_middleware(options: HttpLoggingOptions) -> Middleware {
    let options = Arc::new(options);

    boxed_middleware(move |ctx: RequestContext, next: Next| {
        let options = Arc::clone(&options);
        Box::pin(async move {
            let path = ctx.path().to_string();
            if options.skip_paths.iter().any(|skip| skip == &path) {
                return next.run(ctx).await;
            }

            let method = ctx.method().to_string();
            let target = if options.include_query {
                ctx.uri()
                    .path_and_query()
                    .map(|pq| pq.as_str().to_string())
                    .unwrap_or_else(|| path.clone())
            } else {
                path
            };
            let start = Instant::now();

            match next.run(ctx.clone()).await {
                Ok(response) => {
                    log_completed(&method, &target, response.status().as_u16(), start, None);
                    Ok(response)
                }
                Err(error) => {
                    // The status is known only once the error becomes a response (a 404, a
                    // 413, or whatever an exception handler chose), so log it then.
                    // The hook runs after the request's span (such as `use_telemetry`'s
                    // `http.request`) has been left: enter it again so the line keeps its
                    // trace context, as it does on the `Ok` path.
                    let message = error.to_string();
                    let span = tracing::Span::current();
                    ctx.on_starting(move |response| {
                        let _entered = span.enter();
                        let status = response.status().as_u16();
                        log_completed(&method, &target, status, start, Some(&message));
                    });
                    Err(error)
                }
            }
        })
    })
}

fn log_completed(method: &str, target: &str, status: u16, start: Instant, error: Option<&str>) {
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let elapsed_ms = format!("{elapsed_ms:.2}");
    match (status, error) {
        (500.., Some(error)) => tracing::error!(
            method = %method,
            path = %target,
            status,
            elapsed_ms = %elapsed_ms,
            error = %error,
            "HTTP request failed"
        ),
        (500.., None) => tracing::error!(
            method = %method,
            path = %target,
            status,
            elapsed_ms = %elapsed_ms,
            "HTTP request failed"
        ),
        (400.., Some(error)) => tracing::warn!(
            method = %method,
            path = %target,
            status,
            elapsed_ms = %elapsed_ms,
            error = %error,
            "HTTP request client error"
        ),
        (400.., None) => tracing::warn!(
            method = %method,
            path = %target,
            status,
            elapsed_ms = %elapsed_ms,
            "HTTP request client error"
        ),
        _ => tracing::info!(
            method = %method,
            path = %target,
            status,
            elapsed_ms = %elapsed_ms,
            "HTTP request completed"
        ),
    }
}

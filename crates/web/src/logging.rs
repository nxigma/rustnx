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

            match next.run(ctx).await {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                    if status >= 500 {
                        tracing::error!(
                            method = %method,
                            path = %target,
                            status,
                            elapsed_ms = format_args!("{elapsed_ms:.2}"),
                            "HTTP request failed"
                        );
                    } else if status >= 400 {
                        tracing::warn!(
                            method = %method,
                            path = %target,
                            status,
                            elapsed_ms = format_args!("{elapsed_ms:.2}"),
                            "HTTP request client error"
                        );
                    } else {
                        tracing::info!(
                            method = %method,
                            path = %target,
                            status,
                            elapsed_ms = format_args!("{elapsed_ms:.2}"),
                            "HTTP request completed"
                        );
                    }
                    Ok(response)
                }
                Err(error) => {
                    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                    tracing::error!(
                        method = %method,
                        path = %target,
                        elapsed_ms = format_args!("{elapsed_ms:.2}"),
                        error = %error,
                        "HTTP request errored"
                    );
                    Err(error)
                }
            }
        })
    })
}

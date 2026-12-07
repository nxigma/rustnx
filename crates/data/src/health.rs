use rustnx_health_checks::{HealthCheck, HealthCheckContext, HealthCheckFuture, HealthCheckResult};

use crate::backend::DbPool;

/// [`HealthCheck`] implementation that probes database connectivity with `SELECT 1`.
pub struct DatabaseHealthCheck {
    pool: DbPool,
    include_error_details: bool,
}

impl DatabaseHealthCheck {
    pub fn new(pool: DbPool) -> Self {
        Self {
            pool,
            include_error_details: false,
        }
    }

    /// Controls whether raw database error text is included in the public [`HealthCheckResult`]
    /// (`false` by default; details are still logged via `tracing::warn!`).
    pub fn with_error_details(mut self, include: bool) -> Self {
        self.include_error_details = include;
        self
    }
}

impl HealthCheck for DatabaseHealthCheck {
    fn check(&self, _context: HealthCheckContext) -> HealthCheckFuture<'_> {
        Box::pin(async move {
            match self.pool.execute_raw("SELECT 1").await {
                Ok(_) => {
                    HealthCheckResult::healthy().with_data("backend", self.pool.backend().as_str())
                }
                Err(err) => {
                    tracing::warn!(
                        backend = self.pool.backend().as_str(),
                        error = %err,
                        "database health check failed"
                    );
                    let result = HealthCheckResult::unhealthy("database connectivity check failed")
                        .with_data("backend", self.pool.backend().as_str());
                    if self.include_error_details {
                        result.with_error(err.to_string())
                    } else {
                        result
                    }
                }
            }
        })
    }
}

use rustnx_health_checks::{HealthCheck, HealthCheckContext, HealthCheckFuture, HealthCheckResult};

use crate::backend::DbPool;

/// [`HealthCheck`] implementation that probes database connectivity with `SELECT 1`.
pub struct DatabaseHealthCheck {
    pool: DbPool,
}

impl DatabaseHealthCheck {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }
}

impl HealthCheck for DatabaseHealthCheck {
    fn check(&self, _context: HealthCheckContext) -> HealthCheckFuture<'_> {
        Box::pin(async move {
            match self.pool.execute_raw("SELECT 1").await {
                Ok(_) => {
                    HealthCheckResult::healthy().with_data("backend", self.pool.backend().as_str())
                }
                Err(err) => HealthCheckResult::unhealthy("database connectivity check failed")
                    .with_error(err.to_string())
                    .with_data("backend", self.pool.backend().as_str()),
            }
        })
    }
}

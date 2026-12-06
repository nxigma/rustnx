use std::sync::Mutex;

use rustnx_hosting::{Options, OptionsServiceCollectionExt, ServiceCollection};

use crate::backend::{DbContextOptions, DbPool, bind_any_query};
use crate::entity::Entity;
use crate::error::{DataError, Result};
use crate::query::DbSet;
use crate::tracker::ChangeTracker;

/// EF Core-like unit of work managing [`DbSet`] access, [`ChangeTracker`], and transactional [`DbContext::save_changes`].
pub struct DbContext {
    pool: DbPool,
    tracker: Mutex<ChangeTracker>,
}

impl DbContext {
    /// Creates a new [`DbContext`] backed by `pool` with a fresh [`ChangeTracker`].
    pub fn new(pool: DbPool) -> Self {
        Self {
            pool,
            tracker: Mutex::new(ChangeTracker::new()),
        }
    }

    /// Returns the underlying [`DbPool`].
    pub fn pool(&self) -> &DbPool {
        &self.pool
    }

    /// Returns a [`DbSet`] for entity type `E`.
    pub fn set<E: Entity>(&self) -> DbSet<'_, E> {
        DbSet::new(&self.pool, &self.tracker)
    }

    /// Returns the number of tracked pending (`Added` / `Modified` / `Deleted`) changes.
    pub fn pending_changes(&self) -> usize {
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_count()
    }

    /// Clears all tracked entities from the [`ChangeTracker`].
    pub fn clear_tracker(&self) {
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// Executes raw SQL against the underlying pool.
    pub async fn execute_raw(&self, sql: &str) -> Result<u64> {
        self.pool.execute_raw(sql).await
    }

    /// Persists all pending tracked changes inside a single database transaction.
    ///
    /// On success, returns the total affected row count and transitions tracked entries
    /// to `Unchanged` (removing `Deleted` entries). On failure, the transaction rolls back.
    pub async fn save_changes(&self) -> Result<usize> {
        let statements = {
            let tracker = self.tracker.lock().unwrap_or_else(|p| p.into_inner());
            tracker.pending_statements(self.pool.backend())
        };

        if statements.is_empty() {
            return Ok(0);
        }

        let mut tx = self.pool.inner().begin().await?;
        let mut total_affected = 0usize;

        for (sql, values) in statements {
            let res = bind_any_query(&sql, values).execute(&mut *tx).await?;
            total_affected += res.rows_affected() as usize;
        }

        tx.commit().await?;

        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .accept_all_changes();

        Ok(total_affected)
    }
}

/// Extension methods on [`ServiceCollection`] for registering [`DbPool`] and [`DbContext`].
pub trait DataServiceCollectionExt {
    /// Registers [`DbContextOptions`], a singleton [`DbPool`], and a scoped [`DbContext`].
    fn add_db_context(&mut self, options: DbContextOptions) -> &mut Self;

    /// Binds [`DbContextOptions`] from `Configuration` section `section`,
    /// registering a singleton [`DbPool`] and a scoped [`DbContext`].
    fn add_db_context_from_configuration(&mut self, section: impl Into<String>) -> &mut Self;
}

impl DataServiceCollectionExt for ServiceCollection {
    fn add_db_context(&mut self, options: DbContextOptions) -> &mut Self {
        self.add_options::<DbContextOptions>().configure(move |o| {
            *o = options.clone();
        });
        register_pool_and_context(self);
        self
    }

    fn add_db_context_from_configuration(&mut self, section: impl Into<String>) -> &mut Self {
        self.add_options::<DbContextOptions>()
            .bind_configuration(section);
        register_pool_and_context(self);
        self
    }
}

fn register_pool_and_context(services: &mut ServiceCollection) {
    services.add_singleton(|ctx| {
        let options = ctx.get::<Options<DbContextOptions>>()?;
        DbPool::connect_lazy(options.value()).map_err(|err| match err {
            DataError::Di(di) => di,
            other => rustnx_hosting::DiError::Host(other.to_string()),
        })
    });

    services.add_scoped(|ctx| {
        let pool = ctx.get::<DbPool>()?;
        Ok(DbContext::new((*pool).clone()))
    });
}

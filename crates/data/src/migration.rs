use std::future::Future;
use std::pin::Pin;

use sea_query::{ColumnDef, Expr, Order, Query, Table, TableCreateStatement, TableDropStatement};
use sqlx::{Executor, Row};

use crate::backend::DbPool;
use crate::entity::col;
use crate::error::Result;

pub type MigrationFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

const MIGRATIONS_TABLE: &str = "__tsnx_migrations";

/// Helper passed to [`Migration::up`] and [`Migration::down`] for DDL execution.
pub struct SchemaManager<'a> {
    pool: &'a DbPool,
}

impl<'a> SchemaManager<'a> {
    pub fn pool(&self) -> &DbPool {
        self.pool
    }

    pub async fn create_table(&self, stmt: &TableCreateStatement) -> Result<()> {
        let sql = self.pool.backend().build_table_create(stmt);
        self.pool.inner().execute(sql.as_str()).await?;
        Ok(())
    }

    pub async fn drop_table(&self, stmt: &TableDropStatement) -> Result<()> {
        let sql = self.pool.backend().build_table_drop(stmt);
        self.pool.inner().execute(sql.as_str()).await?;
        Ok(())
    }

    pub async fn execute(&self, sql: &str) -> Result<u64> {
        self.pool.execute_raw(sql).await
    }
}

/// Code-first schema migration.
pub trait Migration: Send + Sync {
    /// Unique ordered identifier (e.g. `"20261203_001_create_orders"`).
    fn id(&self) -> &str;

    /// Applies the migration.
    fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a>;

    /// Reverts the migration.
    fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a>;
}

/// Applies and rolls back [`Migration`]s while tracking history in `__tsnx_migrations`.
pub struct Migrator {
    pool: DbPool,
    migrations: Vec<Box<dyn Migration>>,
}

impl Migrator {
    pub fn new(pool: DbPool, migrations: Vec<Box<dyn Migration>>) -> Self {
        Self { pool, migrations }
    }

    /// Ensures the migration history table exists.
    pub async fn ensure_history_table(&self) -> Result<()> {
        let stmt = Table::create()
            .table(col(MIGRATIONS_TABLE))
            .if_not_exists()
            .col(
                ColumnDef::new(col("id"))
                    .string_len(255)
                    .not_null()
                    .primary_key(),
            )
            .take();

        let schema = SchemaManager { pool: &self.pool };
        schema.create_table(&stmt).await
    }

    /// Returns the list of already-applied migration IDs in ascending order.
    pub async fn applied_migrations(&self) -> Result<Vec<String>> {
        self.ensure_history_table().await?;
        let mut select = Query::select();
        select
            .column(col("id"))
            .from(col(MIGRATIONS_TABLE))
            .order_by(col("id"), Order::Asc);
        let (sql, values) = self.pool.backend().build_select(&select);
        let rows = self.pool.fetch_all_bound(&sql, values).await?;
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            ids.push(row.try_get::<String, _>(0)?);
        }
        Ok(ids)
    }

    /// Applies all pending migrations in order and returns the newly applied migration IDs.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        let applied = self.applied_migrations().await?;
        let schema = SchemaManager { pool: &self.pool };
        let mut newly_applied = Vec::new();

        for migration in &self.migrations {
            let id = migration.id().to_string();
            if applied.iter().any(|a| a == &id) {
                continue;
            }

            migration.up(&schema).await?;

            let mut insert = Query::insert();
            insert
                .into_table(col(MIGRATIONS_TABLE))
                .columns([col("id")])
                .values_panic([id.clone().into()]);
            let (sql, values) = self.pool.backend().build_insert(&insert);
            self.pool.execute_bound(&sql, values).await?;
            newly_applied.push(id);
        }

        Ok(newly_applied)
    }

    /// Rolls back the most recently applied migration, returning its ID if one was rolled back.
    pub async fn rollback_last(&self) -> Result<Option<String>> {
        let applied = self.applied_migrations().await?;
        let Some(last_id) = applied.last().cloned() else {
            return Ok(None);
        };

        let Some(migration) = self.migrations.iter().find(|m| m.id() == last_id) else {
            return Err(crate::error::DataError::Migration(format!(
                "applied migration '{last_id}' not found in migrator"
            )));
        };

        let schema = SchemaManager { pool: &self.pool };
        migration.down(&schema).await?;

        let mut delete = Query::delete();
        delete
            .from_table(col(MIGRATIONS_TABLE))
            .and_where(Expr::col(col("id")).eq(last_id.clone()));
        let (sql, values) = self.pool.backend().build_delete(&delete);
        self.pool.execute_bound(&sql, values).await?;

        Ok(Some(last_id))
    }
}

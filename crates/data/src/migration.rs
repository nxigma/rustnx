use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use sea_query::{ColumnDef, Expr, Order, Query, Table, TableCreateStatement, TableDropStatement};
use sqlx::{Executor, Row};

use crate::backend::DbPool;
use crate::entity::col;
use crate::error::{DataError, Result};

pub type MigrationFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

const MIGRATIONS_TABLE: &str = "__rustnx_migrations";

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

/// Applies and rolls back [`Migration`]s while tracking history in `__rustnx_migrations`.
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

    /// Loads `<id>.up.sql` (and optional `<id>.down.sql`) migrations from `dir`.
    pub fn from_dir(pool: DbPool, dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        if !dir.exists() {
            return Ok(Self::new(pool, Vec::new()));
        }

        let entries = fs::read_dir(dir).map_err(|err| {
            DataError::Migration(format!(
                "failed to read migrations directory {}: {err}",
                dir.display()
            ))
        })?;

        let mut pairs: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|err| DataError::Migration(err.to_string()))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(id) = file_name.strip_suffix(".up.sql") {
                let id = id.to_string();
                pairs.entry(id).or_default().0 = Some(path);
            } else if let Some(id) = file_name.strip_suffix(".down.sql") {
                let id = id.to_string();
                pairs.entry(id).or_default().1 = Some(path);
            }
        }

        let mut migrations: Vec<Box<dyn Migration>> = Vec::new();
        for (id, (up_path, down_path)) in pairs {
            let Some(up_path) = up_path else {
                continue;
            };
            let up_sql = fs::read_to_string(&up_path).map_err(|err| {
                DataError::Migration(format!("failed to read {}: {err}", up_path.display()))
            })?;
            let down_sql = match down_path {
                Some(path) => Some(fs::read_to_string(&path).map_err(|err| {
                    DataError::Migration(format!("failed to read {}: {err}", path.display()))
                })?),
                None => None,
            };
            migrations.push(Box::new(SqlFileMigration {
                id,
                up_sql,
                down_sql,
            }));
        }

        Ok(Self::new(pool, migrations))
    }

    /// Returns the status (`applied: true/false`) of every migration known to this migrator.
    pub async fn status(&self) -> Result<Vec<MigrationStatus>> {
        let applied = self.applied_migrations().await?;
        Ok(self
            .migrations
            .iter()
            .map(|m| {
                let id = m.id().to_string();
                let is_applied = applied.iter().any(|a| a == &id);
                MigrationStatus {
                    id,
                    applied: is_applied,
                }
            })
            .collect())
    }
}

/// Static metadata generated at compile time by `rustnx-data-build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationMeta {
    pub id: &'static str,
    pub version: &'static str,
    pub name: &'static str,
    pub checksum: &'static str,
}

/// Status of a migration in [`Migrator::status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatus {
    pub id: String,
    pub applied: bool,
}

/// A SQL-file-backed [`Migration`] (`<id>.up.sql` / `<id>.down.sql`).
pub struct SqlFileMigration {
    id: String,
    up_sql: String,
    down_sql: Option<String>,
}

impl SqlFileMigration {
    /// Creates an embedded SQL migration from static/owned SQL strings.
    pub fn embedded(
        id: impl Into<String>,
        up_sql: impl Into<String>,
        down_sql: Option<&str>,
    ) -> Self {
        Self {
            id: id.into(),
            up_sql: up_sql.into(),
            down_sql: down_sql.map(ToOwned::to_owned),
        }
    }
}

impl Migration for SqlFileMigration {
    fn id(&self) -> &str {
        &self.id
    }

    fn up<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            if !self.up_sql.trim().is_empty() {
                schema.execute(&self.up_sql).await?;
            }
            Ok(())
        })
    }

    fn down<'a>(&'a self, schema: &'a SchemaManager<'a>) -> MigrationFuture<'a> {
        Box::pin(async move {
            let Some(down_sql) = &self.down_sql else {
                return Err(DataError::Migration(format!(
                    "migration '{}' has no .down.sql file",
                    self.id
                )));
            };
            if !down_sql.trim().is_empty() {
                schema.execute(down_sql).await?;
            }
            Ok(())
        })
    }
}

/// Scaffolds a timestamped `<id>.up.sql` and `<id>.down.sql` pair in `dir`.
pub fn scaffold_sql_migration(dir: impl AsRef<Path>, name: &str) -> Result<(PathBuf, PathBuf)> {
    let dir = dir.as_ref();
    fs::create_dir_all(dir).map_err(|err| {
        DataError::Migration(format!(
            "failed to create migrations directory {}: {err}",
            dir.display()
        ))
    })?;

    let sanitized: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('_');
    if sanitized.is_empty() {
        return Err(DataError::Migration(
            "migration name must contain alphanumeric characters".to_string(),
        ));
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let id = format!("{ts}_{sanitized}");
    let up_path = dir.join(format!("{id}.up.sql"));
    let down_path = dir.join(format!("{id}.down.sql"));

    fs::write(&up_path, format!("-- Migration {id} (up)\n")).map_err(|err| {
        DataError::Migration(format!("failed to write {}: {err}", up_path.display()))
    })?;
    fs::write(&down_path, format!("-- Migration {id} (down)\n")).map_err(|err| {
        DataError::Migration(format!("failed to write {}: {err}", down_path.display()))
    })?;

    Ok((up_path, down_path))
}

pub mod backend;
pub mod context;
pub mod entity;
pub mod error;
pub mod health;
pub mod migration;
pub mod query;
pub mod tracker;

pub use backend::{
    DbBackend, DbContextOptions, DbPool, SqliteJournalMode, SqliteOptions, SqliteSynchronous,
};
pub use context::{DataServiceCollectionExt, DbContext, DbTransaction};
pub use entity::{Entity, col};
pub use error::{DataError, Result};
pub use health::DatabaseHealthCheck;
pub use migration::{
    AppliedMigration, Migration, MigrationFuture, MigrationMeta, MigrationState, MigrationStatus,
    MigrationStatusEntry, Migrator, SchemaManager, SqlFileMigration, scaffold_sql_migration,
};
pub use query::{DbQuery, DbSet};
pub use sea_query::{ColumnDef, Expr, Order, Table};
pub use sqlx::Row;
pub use tracker::{ChangeTracker, EntityState, QueryTrackingBehavior};

/// Includes the `migration_registry.rs` generated in `OUT_DIR` by `rustnx-data-build`.
#[macro_export]
macro_rules! include_migrations {
    () => {
        include!(concat!(env!("OUT_DIR"), "/migration_registry.rs"));
    };
    ($file:expr) => {
        include!(concat!(env!("OUT_DIR"), "/", $file));
    };
}

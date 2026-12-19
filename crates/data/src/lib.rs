pub mod backend;
pub mod column;
pub mod context;
pub mod entity;
pub mod error;
pub mod health;
pub mod migration;
pub mod model;
pub mod model_builder;
pub mod query;
pub mod tracker;

extern crate self as rustnx_data;

pub use backend::{
    DbBackend, DbContextOptions, DbPool, SqliteJournalMode, SqliteOptions, SqliteSynchronous,
};
pub use column::{Column, ColumnExpr};
pub use context::{DataServiceCollectionExt, DbContext, DbTransaction};
pub use entity::{Entity, col};
pub use error::{DataError, Result};
pub use health::DatabaseHealthCheck;
pub use migration::{
    AppliedMigration, Migration, MigrationFuture, MigrationMeta, MigrationState, MigrationStatus,
    MigrationStatusEntry, Migrator, SchemaManager, SqlFileMigration, scaffold_sql_migration,
};
pub use model::{
    ColumnMetadata, DeleteBehavior, EntityMetadata, IndexMetadata, KeyMetadata, Navigation,
    PropertyConfig, RelationKind, RelationMetadata,
};
pub use model_builder::{
    ColumnList, EntityTypeBuilder, EntityTypeConfiguration, ModelBuilder, ModelMetadata,
    OnModelCreating, PropertyBuilder, RelationBuilder, cached_model, cached_model_for,
};
pub use query::{DbQuery, DbSet};
pub use rustnx_data_macros::Entity;
pub use sea_query::{ColumnDef, Expr, Order, Table};
pub use sqlx::Row;
pub use tracker::{ChangeTracker, EntityState, QueryTrackingBehavior};

#[doc(hidden)]
pub mod __private {
    pub use sea_query;
    pub use sqlx;
}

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

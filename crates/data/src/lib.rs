#![doc = include_str!("../README.md")]
// Without a driver feature the crate only type-checks (nothing can connect), so the
// driver-specific code paths are unused.
#![cfg_attr(
    not(any(feature = "sqlite", feature = "postgres", feature = "mysql")),
    allow(unused, unreachable_code, unreachable_patterns, dead_code)
)]
pub mod backend;
pub mod case;
pub mod column;
pub mod context;
pub mod entity;
pub mod error;
pub mod filters;
pub mod health;
mod include;
pub mod interceptor;
pub mod migration;
pub mod model;
pub mod model_builder;
pub mod navigation;
pub mod projection;
pub mod query;
pub mod raw;
pub mod row;
pub mod tracker;
mod value;

extern crate self as rustnx_data;

pub use backend::{
    ContextPool, DbBackend, DbColumnIndex, DbContextOptions, DbDecode, DbPool, DbRow,
    SqliteJournalMode, SqliteOptions, SqliteSynchronous,
};
pub use case::{Case, CaseWhen, case};
pub use column::{AggregateExpr, Column, ColumnExpr, Numeric, SameSqlType, count};
pub use context::{DataServiceCollectionExt, DbContext, DbContextBase, DbTransaction};
pub use entity::{Entity, col};
pub use error::{DataError, Result};
pub use filters::FilterContext;
pub use health::DatabaseHealthCheck;
pub use interceptor::{
    CommandEvent, CommandKind, EntityEntryMut, InterceptorFuture, PendingChange, SaveChangesEvent,
    SaveChangesInterceptor,
};
pub use migration::{
    AppliedMigration, Migration, MigrationFuture, MigrationMeta, MigrationState, MigrationStatus,
    MigrationStatusEntry, Migrator, SchemaManager, SqlFileMigration, scaffold_sql_migration,
};
pub use model::{
    ColumnMetadata, DeleteBehavior, EntityMetadata, IndexMetadata, KeyMetadata, Navigation,
    PropertyConfig, RelationKind, RelationMetadata,
};
pub use model_builder::{
    CollectionBuilder, ColumnList, EntityTypeBuilder, EntityTypeConfiguration, ModelBuilder,
    ModelMetadata, OnModelCreating, PropertyBuilder, RelationBuilder, cached_model,
    cached_model_for,
};
pub use navigation::{NavigationValue, OrderKey};
pub use projection::{FromRow, Projection, SelectExpression};
pub use query::{DbQuery, DbSelectQuery, DbSet, UpdateSetters, UpsertOn, UpsertOutcome};
pub use raw::{SqlCommand, SqlFragment, SqlQuery};
pub use row::{RowColumns, RowExpr, row};
pub use rustnx_data_macros::{DbContext, DbValue, Entity, FromRow};
pub use sea_query::{ColumnDef, Expr, Order, Table, Value};
pub use sqlx::Row;
pub use tracker::{ChangeTracker, EntityState, QueryTrackingBehavior};
#[cfg(feature = "json")]
pub use value::Json;
pub use value::{
    ColumnInput, ColumnRef, ColumnType, Converted, CustomColumnType, CustomStoreType, DbValue,
    ValueConverter,
};

#[doc(hidden)]
pub mod __private {
    pub use std::marker::PhantomData;

    pub use sea_query;
    pub use sqlx;

    use crate::entity::Entity;
    use crate::model_builder::{EntityTypeConfiguration, ModelBuilder, OnModelCreating};

    pub trait __ApplyEntityConfiguration<E: Entity> {
        fn __rustnx_apply_entity_configuration(self, model: &mut ModelBuilder);
    }

    impl<E: Entity> __ApplyEntityConfiguration<E> for &PhantomData<E> {
        fn __rustnx_apply_entity_configuration(self, model: &mut ModelBuilder) {
            model.add_entity::<E>();
        }
    }

    impl<E: Entity + EntityTypeConfiguration> __ApplyEntityConfiguration<E> for PhantomData<E> {
        fn __rustnx_apply_entity_configuration(self, model: &mut ModelBuilder) {
            model.add_configured::<E>();
        }
    }

    pub trait __ApplyOnModelCreating<C> {
        fn __rustnx_apply_on_model_creating(self, model: &mut ModelBuilder);
    }

    impl<C> __ApplyOnModelCreating<C> for &PhantomData<C> {
        fn __rustnx_apply_on_model_creating(self, _model: &mut ModelBuilder) {}
    }

    impl<C: OnModelCreating> __ApplyOnModelCreating<C> for PhantomData<C> {
        fn __rustnx_apply_on_model_creating(self, model: &mut ModelBuilder) {
            C::on_model_creating(model);
        }
    }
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

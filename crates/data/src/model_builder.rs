use std::any::{TypeId, type_name};
use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, OnceLock};

use crate::column::{Column, ColumnExpr};
use crate::entity::Entity;
use crate::error::{DataError, Result};
use crate::filters::{FilterContext, QueryFilters};
use crate::model::{
    DeleteBehavior, EntityMetadata, IndexMetadata, KeyMetadata, Navigation, RelationKind,
    RelationMetadata,
};
use crate::value::{ColumnType, DbValue};

/// Fluent configuration for one entity type.
///
/// Implement this trait to configure indexes, composite keys, precision, and
/// relations. The configuration is applied when the entity is added to a
/// [`ModelBuilder`].
pub trait EntityTypeConfiguration: Entity {
    /// Configures the entity on `builder`.
    fn configure(builder: &mut EntityTypeBuilder<Self>);
}

/// Builds a model by configuring entities for a context.
pub trait OnModelCreating {
    /// Adds entities and model-wide settings to `model`.
    fn on_model_creating(_model: &mut ModelBuilder) {}
}

/// A column or tuple of columns belonging to entity `E`.
///
/// Implemented for [`Column`] and tuples of up to eight columns.
pub trait ColumnList<E: Entity> {
    /// Returns the ordered database column names.
    fn column_names(self) -> Vec<&'static str>;
}

impl<E: Entity, T: DbValue> ColumnList<E> for Column<E, T> {
    fn column_names(self) -> Vec<&'static str> {
        vec![self.name()]
    }
}

macro_rules! impl_column_list_tuple {
    ($(($ty:ident, $var:ident)),+) => {
        impl<E: Entity, $($ty: ColumnList<E>),+> ColumnList<E> for ($($ty,)+) {
            fn column_names(self) -> Vec<&'static str> {
                let ($($var,)+) = self;
                let mut columns = Vec::new();
                $(columns.extend($var.column_names());)+
                columns
            }
        }
    };
}

impl_column_list_tuple!((A, a), (B, b));
impl_column_list_tuple!((A, a), (B, b), (C, c));
impl_column_list_tuple!((A, a), (B, b), (C, c), (D, d));
impl_column_list_tuple!((A, a), (B, b), (C, c), (D, d), (F, f));
impl_column_list_tuple!((A, a), (B, b), (C, c), (D, d), (F, f), (G, g));
impl_column_list_tuple!((A, a), (B, b), (C, c), (D, d), (F, f), (G, g), (H, h));
impl_column_list_tuple!(
    (A, a),
    (B, b),
    (C, c),
    (D, d),
    (F, f),
    (G, g),
    (H, h),
    (I, i)
);

/// Mutable builder for an entity's model metadata.
pub struct EntityTypeBuilder<E: Entity> {
    metadata: EntityMetadata,
    errors: Vec<String>,
    _marker: PhantomData<fn() -> E>,
}

impl<E: Entity> EntityTypeBuilder<E> {
    /// Creates a builder seeded with `E::metadata()`.
    pub fn new() -> Self {
        Self::from_metadata(E::metadata())
    }

    /// Creates a builder seeded with existing metadata.
    pub fn from_metadata(metadata: EntityMetadata) -> Self {
        Self {
            metadata,
            errors: Vec::new(),
            _marker: PhantomData,
        }
    }

    /// Returns the metadata accumulated so far.
    pub fn metadata(&self) -> &EntityMetadata {
        &self.metadata
    }

    /// Configures a mapped property.
    ///
    /// The returned builder updates the metadata column matching the column
    /// handle. An unmapped column is reported when the model is built.
    pub fn property<T: DbValue>(&mut self, column: Column<E, T>) -> PropertyBuilder<'_, E, T> {
        let column_index = self
            .metadata
            .columns
            .iter()
            .position(|candidate| candidate.name == column.name());
        if column_index.is_none() {
            self.errors.push(format!(
                "entity '{}' does not map column '{}'",
                self.metadata.table,
                column.name()
            ));
        }
        PropertyBuilder {
            builder: self,
            column_index,
            _marker: PhantomData,
        }
    }

    /// Adds a non-unique index over one or more columns.
    pub fn has_index<C>(&mut self, columns: C) -> &mut Self
    where
        C: ColumnList<E>,
    {
        self.metadata.indexes.push(IndexMetadata {
            columns: columns.column_names(),
            unique: false,
            name: None,
        });
        self
    }

    /// Adds a unique index over one or more columns.
    pub fn has_unique_index<C>(&mut self, columns: C) -> &mut Self
    where
        C: ColumnList<E>,
    {
        self.metadata.indexes.push(IndexMetadata {
            columns: columns.column_names(),
            unique: true,
            name: None,
        });
        self
    }

    /// Replaces the entity's primary key with one or more columns.
    pub fn has_key<C>(&mut self, columns: C) -> &mut Self
    where
        C: ColumnList<E>,
    {
        self.metadata.key = KeyMetadata {
            columns: columns.column_names(),
        };
        self
    }

    /// Configures a reference navigation (EF Core `HasOne`): `Order::CUSTOMER`.
    ///
    /// Chain `with_many` / `with_one` for the inverse navigation, `has_foreign_key` for the
    /// foreign key on this entity, and `has_principal_key` when the target is referenced by a
    /// column other than its primary key.
    pub fn has_one<T>(&mut self, navigation: Navigation<E, T>) -> RelationBuilder<'_, E, T> {
        let relation_index = self.relation_slot(
            navigation.name(),
            navigation.kind(),
            type_name::<T>(),
            RelationKind::HasOne,
        );
        RelationBuilder {
            builder: self,
            relation_index,
            _marker: PhantomData,
        }
    }

    /// Configures a collection navigation from the principal side (EF Core `HasMany`):
    /// `Customer::ORDERS`.
    ///
    /// Chain `with_one` for the inverse reference and `has_foreign_key` for the foreign key
    /// column on the target entity.
    pub fn has_many<T>(&mut self, navigation: Navigation<E, T>) -> CollectionBuilder<'_, E, T> {
        let relation_index = self.relation_slot(
            navigation.name(),
            navigation.kind(),
            type_name::<T>(),
            RelationKind::HasMany,
        );
        CollectionBuilder {
            builder: self,
            relation_index,
            _marker: PhantomData,
        }
    }

    fn relation_slot(
        &mut self,
        name: &'static str,
        kind: RelationKind,
        target: &'static str,
        expected: RelationKind,
    ) -> usize {
        if kind != expected {
            let (method, wanted) = match expected {
                RelationKind::HasOne => ("has_one", "a reference (`Option<T>`)"),
                RelationKind::HasMany => ("has_many", "a collection (`Vec<T>`)"),
            };
            self.errors.push(format!(
                "{method}: navigation '{name}' on entity '{}' is not {wanted} navigation",
                self.metadata.table
            ));
        }
        match self
            .metadata
            .relations
            .iter()
            .position(|relation| relation.name == name)
        {
            Some(index) => {
                let relation = &self.metadata.relations[index];
                if relation.target != target {
                    self.errors.push(format!(
                        "relation '{name}' on entity '{}' targets '{}' instead of '{target}'",
                        self.metadata.table, relation.target,
                    ));
                }
                index
            }
            None => {
                self.metadata.relations.push(RelationMetadata {
                    name,
                    target,
                    kind,
                    foreign_key: None,
                    principal_key: None,
                    inverse: None,
                    delete_behavior: None,
                });
                self.metadata.relations.len() - 1
            }
        }
    }

    /// Validates the accumulated metadata and builds it.
    pub fn build(self) -> Result<EntityMetadata> {
        let mut errors = self.errors;
        errors.extend(validate_entity(&self.metadata));
        if errors.is_empty() {
            Ok(self.metadata)
        } else {
            Err(DataError::InvalidEntity(errors.join("; ")))
        }
    }

    fn finish(self) -> (EntityMetadata, Vec<String>) {
        (self.metadata, self.errors)
    }
}

impl<E: Entity> Default for EntityTypeBuilder<E> {
    fn default() -> Self {
        Self::new()
    }
}

/// Fluent builder for one mapped property.
pub struct PropertyBuilder<'a, E: Entity, T> {
    builder: &'a mut EntityTypeBuilder<E>,
    column_index: Option<usize>,
    _marker: PhantomData<fn() -> T>,
}

impl<E: Entity, T> PropertyBuilder<'_, E, T> {
    /// Sets numeric precision and scale.
    pub fn has_precision(&mut self, precision: u8, scale: u8) -> &mut Self {
        if let Some(index) = self.column_index {
            let column = &mut self.builder.metadata.columns[index];
            column.precision = Some(precision);
            column.scale = Some(scale);
            if let Some(col_ty) = column.column_type {
                column.column_type =
                    Some(col_ty.with_precision_scale(Some(precision), Some(scale)));
            }
        }
        self
    }

    /// Sets numeric scale without changing precision.
    pub fn has_scale(&mut self, scale: u8) -> &mut Self {
        if let Some(index) = self.column_index {
            let column = &mut self.builder.metadata.columns[index];
            column.scale = Some(scale);
            if let Some(col_ty) = column.column_type {
                column.column_type =
                    Some(col_ty.with_precision_scale(column.precision, Some(scale)));
            }
        }
        self
    }

    /// Sets the maximum length for a string-like column.
    pub fn has_max_length(&mut self, max_length: u32) -> &mut Self {
        if let Some(index) = self.column_index {
            let column = &mut self.builder.metadata.columns[index];
            column.max_length = Some(max_length);
            if let Some(col_ty) = column.column_type {
                column.column_type = Some(col_ty.with_max_length(Some(max_length)));
            }
        }
        self
    }
}

/// Fluent builder for one navigation relation.
pub struct RelationBuilder<'a, E: Entity, T> {
    builder: &'a mut EntityTypeBuilder<E>,
    relation_index: usize,
    _marker: PhantomData<fn() -> T>,
}

impl<E: Entity, T: Entity> RelationBuilder<'_, E, T> {
    /// Configures the inverse collection navigation on the target entity (one-to-many).
    pub fn with_many(&mut self, navigation: Navigation<T, E>) -> &mut Self {
        set_inverse(
            self.builder,
            self.relation_index,
            navigation.name(),
            navigation.kind(),
            RelationKind::HasMany,
        );
        self
    }

    /// Configures the inverse reference navigation on the target entity (one-to-one).
    ///
    /// The side that calls `has_foreign_key` is the dependent; configure the relation from
    /// that side, or from the principal side without a foreign key.
    pub fn with_one(&mut self, navigation: Navigation<T, E>) -> &mut Self {
        set_inverse(
            self.builder,
            self.relation_index,
            navigation.name(),
            navigation.kind(),
            RelationKind::HasOne,
        );
        self
    }

    /// Sets the foreign key column on this entity.
    pub fn has_foreign_key<K: DbValue>(&mut self, column: Column<E, K>) -> &mut Self {
        self.builder.metadata.relations[self.relation_index].foreign_key = Some(column.name());
        self
    }

    /// Sets the target column the foreign key references, when it is not the target's
    /// primary key (EF Core `HasPrincipalKey`).
    pub fn has_principal_key<K: DbValue>(&mut self, column: Column<T, K>) -> &mut Self {
        self.builder.metadata.relations[self.relation_index].principal_key = Some(column.name());
        self
    }

    /// Sets the relation's delete behavior.
    pub fn on_delete(&mut self, behavior: DeleteBehavior) -> &mut Self {
        self.builder.metadata.relations[self.relation_index].delete_behavior = Some(behavior);
        self
    }
}

/// Fluent builder for a collection navigation configured from the principal side.
pub struct CollectionBuilder<'a, E: Entity, T> {
    builder: &'a mut EntityTypeBuilder<E>,
    relation_index: usize,
    _marker: PhantomData<fn() -> T>,
}

impl<E: Entity, T: Entity> CollectionBuilder<'_, E, T> {
    /// Configures the inverse reference navigation on the target entity.
    pub fn with_one(&mut self, navigation: Navigation<T, E>) -> &mut Self {
        set_inverse(
            self.builder,
            self.relation_index,
            navigation.name(),
            navigation.kind(),
            RelationKind::HasOne,
        );
        self
    }

    /// Sets the foreign key column on the target entity.
    pub fn has_foreign_key<K: DbValue>(&mut self, column: Column<T, K>) -> &mut Self {
        self.builder.metadata.relations[self.relation_index].foreign_key = Some(column.name());
        self
    }

    /// Sets the column of this entity the foreign key references, when it is not the
    /// primary key (EF Core `HasPrincipalKey`).
    pub fn has_principal_key<K: DbValue>(&mut self, column: Column<E, K>) -> &mut Self {
        self.builder.metadata.relations[self.relation_index].principal_key = Some(column.name());
        self
    }

    /// Sets the relation's delete behavior.
    pub fn on_delete(&mut self, behavior: DeleteBehavior) -> &mut Self {
        self.builder.metadata.relations[self.relation_index].delete_behavior = Some(behavior);
        self
    }
}

fn set_inverse<E: Entity>(
    builder: &mut EntityTypeBuilder<E>,
    relation_index: usize,
    name: &'static str,
    kind: RelationKind,
    expected: RelationKind,
) {
    if kind != expected {
        let (method, wanted) = match expected {
            RelationKind::HasOne => ("with_one", "a reference"),
            RelationKind::HasMany => ("with_many", "a collection"),
        };
        builder.errors.push(format!(
            "{method}: inverse navigation '{name}' on relation '{}' is not {wanted} navigation",
            builder.metadata.relations[relation_index].name
        ));
    }
    builder.metadata.relations[relation_index].inverse = Some(name);
}

/// Model-wide validation and metadata checks.
fn validate_entity(metadata: &EntityMetadata) -> Vec<String> {
    let mut errors = Vec::new();
    let mut columns = HashSet::new();
    for column in &metadata.columns {
        if !columns.insert(column.name) {
            errors.push(format!(
                "entity '{}' declares duplicate column '{}'",
                metadata.table, column.name
            ));
        }
        if let Some(col_ty) = column.column_type {
            if column.max_length.is_some() && !matches!(col_ty, ColumnType::String(_)) {
                errors.push(format!(
                    "column '{}' on entity '{}' has max_length, which requires a string store type (got {:?})",
                    column.name, metadata.table, col_ty
                ));
            }
            if (column.precision.is_some() || column.scale.is_some())
                && !matches!(
                    col_ty,
                    ColumnType::Decimal(_)
                        | ColumnType::SmallInt
                        | ColumnType::Integer
                        | ColumnType::BigInt
                        | ColumnType::Float
                        | ColumnType::Double
                )
            {
                errors.push(format!(
                    "column '{}' on entity '{}' has precision/scale, which requires a numeric store type (got {:?})",
                    column.name, metadata.table, col_ty
                ));
            }
        }
    }

    for key in &metadata.key.columns {
        if !columns.contains(key) {
            errors.push(format!(
                "entity '{}' has key column '{}' that is not mapped",
                metadata.table, key
            ));
        }
    }

    for index in &metadata.indexes {
        for column in &index.columns {
            if !columns.contains(column) {
                errors.push(format!(
                    "entity '{}' has index column '{}' that is not mapped",
                    metadata.table, column
                ));
            }
        }
    }

    for relation in &metadata.relations {
        // A `HasMany` foreign key is a column of the target; the model checks it.
        if relation.kind == RelationKind::HasOne
            && let Some(foreign_key) = relation.foreign_key
            && !columns.contains(foreign_key)
        {
            errors.push(format!(
                "relation '{}' on entity '{}' uses unknown foreign key column '{}'",
                relation.name, metadata.table, foreign_key
            ));
        }
    }

    errors
}

/// Metadata for a complete model.
#[derive(Clone)]
pub struct ModelMetadata {
    /// Optional default schema shared by model entities.
    pub default_schema: Option<&'static str>,
    /// Entity metadata in registration order.
    pub entities: Vec<EntityMetadata>,
    query_filters: QueryFilters,
    relations: HashMap<(&'static str, &'static str), std::result::Result<ResolvedRelation, String>>,
}

/// A navigation's join, resolved when the model is built: rows of the target whose
/// `target_column` equals the owner's `owner_column`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedRelation {
    pub(crate) kind: RelationKind,
    pub(crate) target_table: &'static str,
    pub(crate) owner_column: &'static str,
    pub(crate) target_column: &'static str,
}

impl std::fmt::Debug for ModelMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelMetadata")
            .field("default_schema", &self.default_schema)
            .field("entities", &self.entities)
            .field("filtered_entities", &self.query_filters.entity_count())
            .finish()
    }
}

/// Compares schema and entity metadata; global query filters are closures and are not
/// compared.
impl PartialEq for ModelMetadata {
    fn eq(&self, other: &Self) -> bool {
        self.default_schema == other.default_schema && self.entities == other.entities
    }
}

impl Eq for ModelMetadata {}

impl ModelMetadata {
    pub(crate) fn query_filters(&self) -> &QueryFilters {
        &self.query_filters
    }

    /// The resolved join of navigation `name` on entity `E`.
    pub(crate) fn relation<E: Entity>(&self, name: &'static str) -> Result<&ResolvedRelation> {
        match self.relations.get(&(type_name::<E>(), name)) {
            Some(Ok(relation)) => Ok(relation),
            Some(Err(message)) => Err(DataError::InvalidEntity(message.clone())),
            None => Err(DataError::InvalidEntity(format!(
                "navigation '{name}' on entity '{}' is not part of this model",
                E::TABLE_NAME
            ))),
        }
    }

    /// Returns entity metadata by database table name.
    pub fn entity(&self, table: &str) -> Option<&EntityMetadata> {
        self.entities.iter().find(|entity| entity.table == table)
    }
}

/// Builder for a context's complete model metadata.
pub struct ModelBuilder {
    default_schema: Option<&'static str>,
    entities: Vec<EntityMetadata>,
    entity_types: Vec<&'static str>,
    errors: Vec<String>,
    query_filters: QueryFilters,
    filtered_tables: Vec<&'static str>,
}

impl ModelBuilder {
    /// Creates an empty model builder.
    pub fn new() -> Self {
        Self {
            default_schema: None,
            entities: Vec::new(),
            entity_types: Vec::new(),
            errors: Vec::new(),
            query_filters: QueryFilters::default(),
            filtered_tables: Vec::new(),
        }
    }

    /// Sets the model-wide default schema.
    pub fn has_default_schema(&mut self, schema: &'static str) -> &mut Self {
        self.default_schema = Some(schema);
        self
    }

    /// Adds a global query filter for `E` (EF Core `HasQueryFilter`).
    ///
    /// Every query over `E` from a context built with this model (`to_list`, `find`,
    /// `count`, `first_or_default`, `stream`, projections, `execute_update`, and
    /// `execute_delete`) gets the filter's predicate, unless the query calls
    /// `ignore_query_filters()`. Several filters on one entity are combined with `AND`.
    ///
    /// The filter runs when a query executes and reads request-scoped values from its
    /// [`FilterContext`]:
    ///
    /// ```ignore
    /// model.has_query_filter::<Order>(|_| Ok(Order::DELETED_AT.is_null()));
    /// model.has_query_filter::<Order>(|f| Ok(Order::TENANT_ID.eq(f.require::<TenantId>()?.0)));
    /// ```
    pub fn has_query_filter<E: Entity>(
        &mut self,
        filter: impl Fn(&FilterContext) -> Result<ColumnExpr<E>> + Send + Sync + 'static,
    ) -> &mut Self {
        self.query_filters.add::<E, _>(filter);
        self.filtered_tables.push(E::TABLE_NAME);
        self
    }

    /// Adds an entity using only its derive-generated metadata.
    pub fn add_entity<E: Entity>(&mut self) -> &mut Self {
        self.entities.push(E::metadata());
        self.entity_types.push(type_name::<E>());
        self
    }

    /// Adds an entity and applies its [`EntityTypeConfiguration`].
    pub fn add_configured<E>(&mut self) -> &mut Self
    where
        E: Entity + EntityTypeConfiguration,
    {
        self.add_entity_with::<E>(|builder| E::configure(builder))
    }

    /// Adds an entity and configures it with a closure.
    pub fn add_entity_with<E>(
        &mut self,
        configure: impl FnOnce(&mut EntityTypeBuilder<E>),
    ) -> &mut Self
    where
        E: Entity,
    {
        let mut builder = EntityTypeBuilder::<E>::new();
        configure(&mut builder);
        let (metadata, errors) = builder.finish();
        self.entities.push(metadata);
        self.entity_types.push(type_name::<E>());
        self.errors.extend(errors);
        self
    }

    /// Validates and builds the model.
    pub fn build(mut self) -> Result<ModelMetadata> {
        let mut errors = std::mem::take(&mut self.errors);
        let mut tables = HashSet::new();
        for entity in &self.entities {
            if !tables.insert(entity.table) {
                errors.push(format!("duplicate table name '{}' in model", entity.table));
            }
            errors.extend(validate_entity(entity));
        }
        for table in &self.filtered_tables {
            if !tables.contains(table) {
                errors.push(format!(
                    "query filter for table '{table}', which is not an entity of this model"
                ));
            }
        }

        link_inverse_relations(&mut self.entities, &self.entity_types);
        let relations = resolve_relations(&self.entities, &self.entity_types, &mut errors);
        let mut seen = HashSet::new();
        errors.retain(|error| seen.insert(error.clone()));

        if errors.is_empty() {
            Ok(ModelMetadata {
                default_schema: self.default_schema,
                entities: self.entities,
                query_filters: self.query_filters,
                relations,
            })
        } else {
            Err(DataError::InvalidEntity(errors.join("; ")))
        }
    }
}

impl Default for ModelBuilder {
    fn default() -> Self {
        Self::new()
    }
}

fn link_inverse_relations(entities: &mut [EntityMetadata], entity_types: &[&'static str]) {
    let mut updates = Vec::new();
    for entity in entities.iter() {
        for relation in &entity.relations {
            let Some(inverse_name) = relation.inverse else {
                continue;
            };
            for (target_index, target_entity) in entities.iter().enumerate() {
                if entity_types.get(target_index).copied() != Some(relation.target) {
                    continue;
                }
                if let Some(target_relation_index) = target_entity
                    .relations
                    .iter()
                    .position(|candidate| candidate.name == inverse_name)
                    && target_entity.relations[target_relation_index]
                        .inverse
                        .is_none()
                {
                    updates.push((target_index, target_relation_index, relation.name));
                }
            }
        }
    }

    for (entity_index, relation_index, inverse) in updates {
        entities[entity_index].relations[relation_index].inverse = Some(inverse);
    }
}

type ResolvedRelations =
    HashMap<(&'static str, &'static str), std::result::Result<ResolvedRelation, String>>;

/// Resolves every navigation to a join (see [`RelationMetadata`] for the side that holds
/// the foreign key). Configuration mistakes go to `errors`; relations that are declared but
/// cannot be used (a target outside the model, a collection without a foreign key, a
/// composite principal key) resolve to an error reported when they are used.
fn resolve_relations(
    entities: &[EntityMetadata],
    entity_types: &[&'static str],
    errors: &mut Vec<String>,
) -> ResolvedRelations {
    let mut resolved = HashMap::new();
    for (owner_index, owner) in entities.iter().enumerate() {
        let Some(owner_type) = entity_types.get(owner_index).copied() else {
            continue;
        };
        for relation in &owner.relations {
            let result = resolve_relation(owner, relation, entities, entity_types, errors);
            resolved.insert((owner_type, relation.name), result);
        }
    }
    resolved
}

fn resolve_relation(
    owner: &EntityMetadata,
    relation: &RelationMetadata,
    entities: &[EntityMetadata],
    entity_types: &[&'static str],
    errors: &mut Vec<String>,
) -> std::result::Result<ResolvedRelation, String> {
    let label = format!("relation '{}' on entity '{}'", relation.name, owner.table);
    let missing_foreign_key =
        || format!("{label} is missing a foreign key; configure it with has_foreign_key");
    let Some(target) = entity_types
        .iter()
        .position(|candidate| *candidate == relation.target)
        .and_then(|index| entities.get(index))
    else {
        if relation.kind == RelationKind::HasOne && relation.foreign_key.is_none() {
            errors.push(missing_foreign_key());
        }
        return Err(format!(
            "{label} targets '{}', which is not an entity of this model",
            relation.target
        ));
    };

    let (owner_column, target_column) = match (relation.kind, relation.foreign_key) {
        // Dependent side: the foreign key is a column of the owner.
        (RelationKind::HasOne, Some(foreign_key)) => {
            let principal = match relation.principal_key {
                Some(column) => column,
                None => single_key(target, &label)?,
            };
            (foreign_key, principal)
        }
        // Principal side: the foreign key is a column of the target, configured here or on
        // the inverse reference.
        (kind, own_foreign_key) => {
            let inverse = relation.inverse.and_then(|name| {
                target.relations.iter().find(|candidate| {
                    candidate.name == name && candidate.kind == RelationKind::HasOne
                })
            });
            let foreign_key = own_foreign_key
                .filter(|_| kind == RelationKind::HasMany)
                .or_else(|| inverse.and_then(|inverse| inverse.foreign_key));
            let Some(foreign_key) = foreign_key else {
                if kind == RelationKind::HasOne {
                    errors.push(missing_foreign_key());
                }
                return Err(missing_foreign_key());
            };
            let principal = match relation
                .principal_key
                .or_else(|| inverse.and_then(|inverse| inverse.principal_key))
            {
                Some(column) => column,
                None => single_key(owner, &label)?,
            };
            (principal, foreign_key)
        }
    };

    let owner_meta = owner.column(owner_column);
    let target_meta = target.column(target_column);
    if owner_meta.is_none() {
        errors.push(format!(
            "{label} uses unknown column '{owner_column}' on '{}'",
            owner.table
        ));
    }
    if target_meta.is_none() {
        errors.push(format!(
            "{label} uses unknown foreign key column '{target_column}' on '{}'",
            target.table
        ));
    }
    if let (Some(owner_meta), Some(target_meta)) = (owner_meta, target_meta)
        && let (Some(owner_type), Some(target_type)) =
            (owner_meta.column_type, target_meta.column_type)
        && !compatible_key_types(owner_type, target_type)
    {
        errors.push(format!(
            "{label} joins '{}.{owner_column}' ({owner_type:?}) to '{}.{target_column}' ({target_type:?}), which have incompatible types",
            owner.table, target.table
        ));
    }
    Ok(ResolvedRelation {
        kind: relation.kind,
        target_table: target.table,
        owner_column,
        target_column,
    })
}

fn single_key(entity: &EntityMetadata, label: &str) -> std::result::Result<&'static str, String> {
    match entity.key.columns.as_slice() {
        [column] => Ok(column),
        _ => Err(format!(
            "{label} references '{}', which has a composite key; configure has_principal_key",
            entity.table
        )),
    }
}

fn compatible_key_types(left: ColumnType, right: ColumnType) -> bool {
    use ColumnType::{BigInt, Integer, SmallInt};
    let integer = |ty| matches!(ty, SmallInt | Integer | BigInt);
    (integer(left) && integer(right))
        || std::mem::discriminant(&left) == std::mem::discriminant(&right)
}

type ModelCache = Mutex<HashMap<TypeId, Arc<ModelMetadata>>>;

fn model_cache() -> &'static ModelCache {
    static CACHE: OnceLock<ModelCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns a cached model for context type `C`, building it once.
///
/// The first call for a `TypeId` runs `configure` and caches the validated
/// model. Later calls return the same `Arc` without running `configure`.
pub fn cached_model<C: 'static>(
    configure: impl FnOnce(&mut ModelBuilder),
) -> Result<Arc<ModelMetadata>> {
    let key = TypeId::of::<C>();
    let mut cache = model_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(model) = cache.get(&key) {
        return Ok(Arc::clone(model));
    }

    let mut builder = ModelBuilder::new();
    configure(&mut builder);
    let model = Arc::new(builder.build()?);
    cache.insert(key, Arc::clone(&model));
    Ok(model)
}

/// Builds and caches the model for an [`OnModelCreating`] context type.
pub fn cached_model_for<C: OnModelCreating + 'static>() -> Result<Arc<ModelMetadata>> {
    cached_model::<C>(C::on_model_creating)
}

use std::collections::HashSet;

use proc_macro::TokenStream;
use proc_macro2::{Literal, Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{
    Attribute, Data, DeriveInput, Fields, GenericArgument, Ident, LitInt, LitStr, Meta,
    PathArguments, Type, parse_macro_input,
};

/// Derives `rustnx_data::Entity` and typed column handles for a struct.
///
/// ```ignore
/// #[derive(Clone, rustnx_data::Entity)]
/// #[entity(table = "orders")]
/// struct Order {
///     #[key]
///     id: i64,
///     #[column(max_length = 32)]
///     status: String,
///     #[concurrency_token]
///     version: i32,
///     #[navigation]
///     items: Vec<OrderItem>,
/// }
/// ```
#[proc_macro_derive(Entity, attributes(entity, key, column, concurrency_token, navigation))]
pub fn derive_entity(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_entity(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Derives `rustnx_data::DbContextBase` for an application context struct.
///
/// Every named field must be a `DbSet<E>`; the derive adds each entity to the
/// model, applies its `EntityTypeConfiguration` when present, and calls the
/// context's `OnModelCreating` implementation when present.
#[proc_macro_derive(DbContext)]
pub fn derive_db_context(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_db_context(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Derives `rustnx_data::Projection` (and therefore `FromRow`) for a named or
/// tuple struct by decoding fields positionally from the selected columns.
#[proc_macro_derive(FromRow)]
pub fn derive_from_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_from_row(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_from_row(input: DeriveInput) -> syn::Result<TokenStream2> {
    let krate = data_crate();
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.span(),
            "#[derive(FromRow)] can only be used on structs",
        ));
    };

    let (field_types, build): (Vec<Type>, TokenStream2) = match &data.fields {
        Fields::Named(fields) => {
            let types: Vec<Type> = fields.named.iter().map(|f| f.ty.clone()).collect();
            let idents: Vec<&Ident> = fields
                .named
                .iter()
                .filter_map(|f| f.ident.as_ref())
                .collect();
            let values: Vec<Ident> = (0..idents.len())
                .map(|idx| format_ident!("__field_{idx}"))
                .collect();
            let assignments = idents
                .iter()
                .zip(&values)
                .map(|(ident, value)| quote!(#ident: #value));
            (
                types.clone(),
                quote! {
                    #(let #values = <#types as #krate::Projection>::from_projected_row(row, __offset)?;
                      __offset += <#types as #krate::Projection>::COLUMN_COUNT;)*
                    ::core::result::Result::Ok(Self { #(#assignments),* })
                },
            )
        }
        Fields::Unnamed(fields) => {
            let types: Vec<Type> = fields.unnamed.iter().map(|f| f.ty.clone()).collect();
            let values: Vec<Ident> = (0..types.len())
                .map(|idx| format_ident!("__field_{idx}"))
                .collect();
            (
                types.clone(),
                quote! {
                    #(let #values = <#types as #krate::Projection>::from_projected_row(row, __offset)?;
                      __offset += <#types as #krate::Projection>::COLUMN_COUNT;)*
                    ::core::result::Result::Ok(Self(#(#values),*))
                },
            )
        }
        Fields::Unit => (Vec::new(), quote!(::core::result::Result::Ok(Self))),
    };

    let mut generics = input.generics.clone();
    {
        let where_clause = generics.make_where_clause();
        for ty in &field_types {
            where_clause
                .predicates
                .push(syn::parse_quote!(#ty: #krate::Projection));
        }
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let ident = &input.ident;
    let count = if field_types.is_empty() {
        quote!(0usize)
    } else {
        quote!(0usize #(+ <#field_types as #krate::Projection>::COLUMN_COUNT)*)
    };

    Ok(quote! {
        impl #impl_generics #krate::Projection for #ident #ty_generics #where_clause {
            const COLUMN_COUNT: usize = #count;

            fn from_projected_row(
                row: &#krate::__private::sqlx::any::AnyRow,
                __offset: usize,
            ) -> #krate::Result<Self> {
                let mut __offset = __offset;
                #build
            }
        }
    })
}

fn expand_db_context(input: DeriveInput) -> syn::Result<TokenStream2> {
    let krate = data_crate();
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            input.generics.span(),
            "generic context structs are not supported by #[derive(DbContext)]",
        ));
    }

    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.span(),
            "#[derive(DbContext)] can only be used on structs",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new(
            data.fields.span(),
            "#[derive(DbContext)] requires a struct with named fields",
        ));
    };
    if fields.named.is_empty() {
        return Err(syn::Error::new(
            data.fields.span(),
            "#[derive(DbContext)] requires at least one DbSet field",
        ));
    }

    let mut field_names = Vec::with_capacity(fields.named.len());
    let mut entity_types = Vec::with_capacity(fields.named.len());
    for field in &fields.named {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new(field.span(), "expected a named field"))?;
        let entity = db_set_entity_type(&field.ty).ok_or_else(|| {
            syn::Error::new_spanned(
                &field.ty,
                "#[derive(DbContext)] fields must have type DbSet<E>",
            )
        })?;
        field_names.push(ident);
        entity_types.push(entity.clone());
    }

    let struct_ident = &input.ident;
    let first_field = &field_names[0];
    let apply_entities = entity_types.iter().map(|entity_ty| {
        quote! {
            #krate::__private::PhantomData::<#entity_ty>
                .__rustnx_apply_entity_configuration(model);
        }
    });

    Ok(quote! {
        impl #krate::DbContextBase for #struct_ident {
            fn new(core: #krate::DbContext) -> #krate::Result<Self> {
                let model = #krate::cached_model::<Self>(|model| {
                    use #krate::__private::__ApplyEntityConfiguration as _;
                    use #krate::__private::__ApplyOnModelCreating as _;

                    #(#apply_entities)*
                    #krate::__private::PhantomData::<#struct_ident>
                        .__rustnx_apply_on_model_creating(model);
                })?;
                let core = core.with_model(model);
                Ok(Self {
                    #(#field_names: core.set::<#entity_types>(),)*
                })
            }

            fn core(&self) -> &#krate::DbContext {
                self.#first_field.context()
            }
        }

        impl #struct_ident {
            /// Builds this context around `core`.
            pub fn new(core: #krate::DbContext) -> #krate::Result<Self> {
                <Self as #krate::DbContextBase>::new(core)
            }

            /// Returns the underlying core context handle.
            pub fn core(&self) -> &#krate::DbContext {
                <Self as #krate::DbContextBase>::core(self)
            }

            /// Returns the underlying database pool.
            pub fn pool(&self) -> &#krate::DbPool {
                <Self as #krate::DbContextBase>::pool(self)
            }

            /// Returns a [`DbSet`](rustnx_data::DbSet) for entity type `E`.
            pub fn set<E: #krate::Entity>(&self) -> #krate::DbSet<E> {
                <Self as #krate::DbContextBase>::set::<E>(self)
            }

            /// Returns the built model for this context.
            pub fn model(&self) -> ::core::option::Option<&#krate::ModelMetadata> {
                <Self as #krate::DbContextBase>::model(self)
            }
        }
    })
}

fn db_set_entity_type(ty: &Type) -> Option<&Type> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    if type_path.qself.is_some() {
        return None;
    }
    let segment = type_path.path.segments.last()?;
    if segment.ident != "DbSet" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    if args.args.len() != 1 {
        return None;
    }
    match args.args.first() {
        Some(GenericArgument::Type(inner)) => Some(inner),
        _ => None,
    }
}

struct ColumnConfig {
    name: Option<LitStr>,
    max_length: Option<u32>,
    precision: Option<u8>,
    scale: Option<u8>,
    skip: bool,
}

struct FieldSpec {
    ident: Ident,
    ty: Type,
    is_key: bool,
    concurrency_token: bool,
    is_navigation: bool,
    column: ColumnConfig,
}

struct MappedField {
    ident: Ident,
    value_ty: Type,
    column_name: LitStr,
    const_ident: Ident,
    nullable: bool,
    concurrency_token: bool,
    max_length: Option<u32>,
    precision: Option<u8>,
    scale: Option<u8>,
}

struct NavigationField {
    ident: Ident,
    target_ty: Type,
    has_many: bool,
}

struct KeyField {
    ident: Ident,
    ty: Type,
    column_name: LitStr,
}

fn expand_entity(input: DeriveInput) -> syn::Result<TokenStream2> {
    let krate = data_crate();
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            input.generics.span(),
            "generic entity structs are not supported by #[derive(Entity)]",
        ));
    }

    let table = parse_entity_attribute(&input.attrs)?;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.span(),
            "#[derive(Entity)] can only be used on structs",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new(
            data.fields.span(),
            "#[derive(Entity)] requires a struct with named fields",
        ));
    };

    let mut specs = Vec::with_capacity(fields.named.len());
    for field in &fields.named {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new(field.span(), "expected a named field"))?;
        specs.push(parse_field(ident, field)?);
    }

    let mut mapped = Vec::new();
    let mut keys = Vec::new();
    let mut navigations = Vec::new();
    let mut skipped = Vec::new();
    let mut seen_columns: HashSet<String> = HashSet::new();

    for spec in specs {
        let field_span = spec.ident.span();
        if spec.is_navigation {
            if spec.is_key
                || spec.concurrency_token
                || spec.column.name.is_some()
                || spec.column.skip
            {
                return Err(syn::Error::new(
                    field_span,
                    "#[navigation] fields cannot also be keys, concurrency tokens, or columns",
                ));
            }
            let (target_ty, has_many) = navigation_target(&spec.ty);
            navigations.push(NavigationField {
                ident: spec.ident.clone(),
                target_ty: target_ty.clone(),
                has_many,
            });
            skipped.push(spec.ident);
            continue;
        }

        if spec.column.skip {
            if spec.is_key {
                return Err(syn::Error::new(
                    field_span,
                    "a key field cannot be skipped with #[column(skip)]",
                ));
            }
            if spec.concurrency_token {
                return Err(syn::Error::new(
                    field_span,
                    "a concurrency token cannot be skipped with #[column(skip)]",
                ));
            }
            skipped.push(spec.ident);
            continue;
        }

        validate_column_type(&spec.ty)?;

        let (value_ty, nullable) = match outer_generic(&spec.ty, "Option") {
            Some(inner) => (inner.clone(), true),
            None => (spec.ty.clone(), false),
        };

        let column_name = match spec.column.name {
            Some(name) => name,
            None => LitStr::new(&ident_name(&spec.ident), field_span),
        };
        if !seen_columns.insert(column_name.value()) {
            return Err(syn::Error::new(
                column_name.span(),
                format!(
                    "duplicate column name '{}' on entity '{}'",
                    column_name.value(),
                    input.ident
                ),
            ));
        }

        if spec.is_key {
            keys.push(KeyField {
                ident: spec.ident.clone(),
                ty: spec.ty.clone(),
                column_name: column_name.clone(),
            });
        }

        let const_ident = format_ident!(
            "{}",
            ident_name(&spec.ident).to_ascii_uppercase(),
            span = field_span
        );
        mapped.push(MappedField {
            ident: spec.ident,
            value_ty,
            column_name,
            const_ident,
            nullable,
            concurrency_token: spec.concurrency_token,
            max_length: spec.column.max_length,
            precision: spec.column.precision,
            scale: spec.column.scale,
        });
    }

    if keys.is_empty() {
        return Err(syn::Error::new(
            input.ident.span(),
            "#[derive(Entity)] requires at least one field marked #[key]",
        ));
    }

    let struct_ident = &input.ident;
    let table_lit = &table;
    let mapped_cols: Vec<&LitStr> = mapped.iter().map(|f| &f.column_name).collect();
    let mapped_idents: Vec<&Ident> = mapped.iter().map(|f| &f.ident).collect();

    let column_metas = mapped.iter().map(|field| {
        let name = &field.column_name;
        let type_name_ty = &field.value_ty;
        let nullable = field.nullable;
        let max_length = option_u32(field.max_length);
        let precision = option_u8(field.precision);
        let scale = option_u8(field.scale);
        let concurrency_token = field.concurrency_token;
        quote! {
            #krate::ColumnMetadata {
                name: #name,
                type_name: ::core::any::type_name::<#type_name_ty>(),
                nullable: #nullable,
                max_length: #max_length,
                precision: #precision,
                scale: #scale,
                concurrency_token: #concurrency_token,
            }
        }
    });

    let relations = navigations.iter().map(|nav| {
        let name = LitStr::new(&ident_name(&nav.ident), nav.ident.span());
        let target_ty = &nav.target_ty;
        let kind = if nav.has_many {
            quote!(#krate::RelationKind::HasMany)
        } else {
            quote!(#krate::RelationKind::HasOne)
        };
        quote! {
            #krate::RelationMetadata {
                name: #name,
                target: ::core::any::type_name::<#target_ty>(),
                kind: #kind,
                foreign_key: ::core::option::Option::None,
                principal_key: ::core::option::Option::None,
                inverse: ::core::option::Option::None,
                delete_behavior: ::core::option::Option::None,
            }
        }
    });

    let key_col_lits: Vec<&LitStr> = keys.iter().map(|key| &key.column_name).collect();
    let key_col_const = &key_col_lits[0];
    let key_idents: Vec<&Ident> = keys.iter().map(|key| &key.ident).collect();
    let key_tys: Vec<&Type> = keys.iter().map(|key| &key.ty).collect();

    let (key_type, key_method, key_value_method, key_values_method) = if keys.len() == 1 {
        let key_type = quote!(#(#key_tys)*);
        let key_method = quote!(self.#(#key_idents)*.clone());
        let key_value_method = quote! {
            fn key_value(
                key: &Self::Key,
            ) -> #krate::__private::sea_query::Value {
                #krate::__private::sea_query::Value::from(key.clone())
            }
        };
        let key_values_method = quote! {
            fn key_values(
                key: &Self::Key,
            ) -> ::std::vec::Vec<#krate::__private::sea_query::Value> {
                ::std::vec![Self::key_value(key)]
            }
        };
        (key_type, key_method, key_value_method, key_values_method)
    } else {
        let key_type = quote!((#(#key_tys),*));
        let key_method = quote!((#(self.#key_idents.clone()),*));
        let key_values = tup_indices(keys.len())
            .map(|idx| quote!(#krate::__private::sea_query::Value::from(key.#idx.clone())));
        let key_values_method = quote! {
            fn key_values(
                key: &Self::Key,
            ) -> ::std::vec::Vec<#krate::__private::sea_query::Value> {
                ::std::vec![#(#key_values),*]
            }
        };
        (key_type, key_method, quote!(), key_values_method)
    };

    let skipped_defaults = skipped
        .iter()
        .map(|ident| quote!(#ident: ::core::default::Default::default()));

    let column_consts = mapped.iter().map(|field| {
        let const_ident = &field.const_ident;
        let value_ty = &field.value_ty;
        let column_name = &field.column_name;
        quote! {
            pub const #const_ident: #krate::Column<Self, #value_ty> =
                #krate::Column::new(#column_name);
        }
    });

    let navigation_consts = navigations.iter().map(|nav| {
        let const_ident = format_ident!(
            "{}",
            ident_name(&nav.ident).to_ascii_uppercase(),
            span = nav.ident.span()
        );
        let name = LitStr::new(&ident_name(&nav.ident), nav.ident.span());
        let target_ty = &nav.target_ty;
        let kind = if nav.has_many {
            quote!(#krate::RelationKind::HasMany)
        } else {
            quote!(#krate::RelationKind::HasOne)
        };
        quote! {
            pub const #const_ident: #krate::Navigation<Self, #target_ty> =
                #krate::Navigation::new(#name, #kind);
        }
    });

    let expanded = quote! {
        impl #struct_ident {
            #(#column_consts)*
            #(#navigation_consts)*
        }

        impl #krate::Entity for #struct_ident {
            type Key = #key_type;

            const TABLE_NAME: &'static str = #table_lit;
            const KEY_COLUMN: &'static str = #key_col_const;

            fn key(&self) -> Self::Key {
                #key_method
            }

            #key_value_method

            #key_values_method

            fn key_columns() -> ::std::vec::Vec<&'static str> {
                ::std::vec![#(#key_col_lits),*]
            }

            fn columns() -> &'static [&'static str] {
                &[#(#mapped_cols),*]
            }

            fn to_values(
                &self,
            ) -> ::std::vec::Vec<#krate::__private::sea_query::Value> {
                ::std::vec![
                    #(#krate::__private::sea_query::Value::from(self.#mapped_idents.clone())),*
                ]
            }

            fn from_row(
                row: &#krate::__private::sqlx::any::AnyRow,
            ) -> #krate::Result<Self> {
                use #krate::__private::sqlx::Row as _;
                ::core::result::Result::Ok(Self {
                    #(#mapped_idents: row.try_get(#mapped_cols)?,)*
                    #(#skipped_defaults),*
                })
            }

            fn metadata() -> #krate::EntityMetadata {
                #krate::EntityMetadata {
                    table: #table_lit,
                    columns: ::std::vec![#(#column_metas),*],
                    key: #krate::KeyMetadata {
                        columns: ::std::vec![#(#key_col_lits),*],
                    },
                    indexes: ::std::vec::Vec::new(),
                    relations: ::std::vec![#(#relations),*],
                }
            }
        }
    };

    Ok(expanded)
}

fn parse_entity_attribute(attrs: &[Attribute]) -> syn::Result<LitStr> {
    let mut table = None;
    for attr in attrs {
        if !attr.path().is_ident("entity") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                if table.is_some() {
                    return Err(meta.error("duplicate `table` in #[entity]"));
                }
                let lit: LitStr = meta.value()?.parse()?;
                table = Some(lit);
                Ok(())
            } else {
                Err(meta.error("unsupported #[entity] attribute; expected `table = \"...\"`"))
            }
        })?;
    }
    table.ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "#[derive(Entity)] requires #[entity(table = \"...\")] on the struct",
        )
    })
}

fn parse_field(ident: Ident, field: &syn::Field) -> syn::Result<FieldSpec> {
    let mut spec = FieldSpec {
        ident,
        ty: field.ty.clone(),
        is_key: false,
        concurrency_token: false,
        is_navigation: false,
        column: ColumnConfig {
            name: None,
            max_length: None,
            precision: None,
            scale: None,
            skip: false,
        },
    };

    for attr in &field.attrs {
        if attr.path().is_ident("key") {
            require_path_attr(attr, "key")?;
            spec.is_key = true;
        } else if attr.path().is_ident("concurrency_token") {
            require_path_attr(attr, "concurrency_token")?;
            spec.concurrency_token = true;
        } else if attr.path().is_ident("navigation") {
            require_path_attr(attr, "navigation")?;
            spec.is_navigation = true;
        } else if attr.path().is_ident("column") {
            parse_column_attr(attr, &mut spec.column)?;
        }
    }

    Ok(spec)
}

fn parse_column_attr(attr: &Attribute, column: &mut ColumnConfig) -> syn::Result<()> {
    match &attr.meta {
        Meta::Path(_) => Ok(()),
        Meta::List(_) => attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                if column.name.is_some() {
                    return Err(meta.error("duplicate `name` in #[column]"));
                }
                let lit: LitStr = meta.value()?.parse()?;
                column.name = Some(lit);
            } else if meta.path.is_ident("max_length") {
                if column.max_length.is_some() {
                    return Err(meta.error("duplicate `max_length` in #[column]"));
                }
                let lit: LitInt = meta.value()?.parse()?;
                column.max_length = Some(lit.base10_parse()?);
            } else if meta.path.is_ident("precision") {
                if column.precision.is_some() {
                    return Err(meta.error("duplicate `precision` in #[column]"));
                }
                let lit: LitInt = meta.value()?.parse()?;
                column.precision = Some(lit.base10_parse()?);
            } else if meta.path.is_ident("scale") {
                if column.scale.is_some() {
                    return Err(meta.error("duplicate `scale` in #[column]"));
                }
                let lit: LitInt = meta.value()?.parse()?;
                column.scale = Some(lit.base10_parse()?);
            } else if meta.path.is_ident("skip") {
                if column.skip {
                    return Err(meta.error("duplicate `skip` in #[column]"));
                }
                column.skip = true;
            } else {
                return Err(meta.error(
                    "unsupported #[column] attribute; expected name, max_length, precision, scale, or skip",
                ));
            }
            Ok(())
        }),
        Meta::NameValue(_) => Err(syn::Error::new_spanned(
            attr,
            "expected #[column(...)] with nested settings",
        )),
    }
}

fn require_path_attr(attr: &Attribute, name: &str) -> syn::Result<()> {
    if matches!(&attr.meta, Meta::Path(_)) {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            attr,
            format!("#[{name}] takes no arguments"),
        ))
    }
}

fn validate_column_type(ty: &Type) -> syn::Result<()> {
    let inner = outer_generic(ty, "Option").unwrap_or(ty);
    if outer_generic(inner, "Option").is_some() {
        return Err(unsupported_column_type(ty));
    }
    let is_supported = match inner {
        Type::Path(type_path) if type_path.qself.is_none() => {
            let Some(segment) = type_path.path.segments.last() else {
                return Err(unsupported_column_type(ty));
            };
            let prefix = type_path
                .path
                .segments
                .iter()
                .take(type_path.path.segments.len() - 1)
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if !matches!(
                prefix.as_str(),
                "" | "std"
                    | "core"
                    | "alloc"
                    | "std::string"
                    | "alloc::string"
                    | "std::vec"
                    | "alloc::vec"
            ) {
                return Err(unsupported_column_type(ty));
            }
            match segment.ident.to_string().as_str() {
                "bool" | "f32" | "f64" | "i16" | "i32" | "i64" | "String" => {
                    matches!(segment.arguments, PathArguments::None)
                }
                "Vec" => is_u8_vec(segment),
                _ => false,
            }
        }
        _ => false,
    };
    if is_supported {
        Ok(())
    } else {
        Err(unsupported_column_type(ty))
    }
}

fn is_u8_vec(segment: &syn::PathSegment) -> bool {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return false;
    };
    if args.args.len() != 1 {
        return false;
    }
    let Some(GenericArgument::Type(Type::Path(inner))) = args.args.first() else {
        return false;
    };
    if inner.qself.is_some() || inner.path.segments.len() != 1 {
        return false;
    }
    inner.path.segments[0].ident == "u8"
        && matches!(inner.path.segments[0].arguments, PathArguments::None)
}

fn unsupported_column_type(ty: &Type) -> syn::Error {
    syn::Error::new_spanned(
        ty,
        "unsupported column type for #[derive(Entity)]; expected bool, f32, f64, i16, i32, i64, String, Vec<u8>, or Option<T> of one of those",
    )
}

fn outer_generic<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if segment.ident != name {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    })
}

fn navigation_target(ty: &Type) -> (&Type, bool) {
    if let Some(inner) = outer_generic(ty, "Vec") {
        (inner, true)
    } else if let Some(inner) = outer_generic(ty, "Option") {
        (inner, false)
    } else {
        (ty, false)
    }
}

fn ident_name(ident: &Ident) -> String {
    let name = ident.to_string();
    name.strip_prefix("r#").unwrap_or(&name).to_string()
}

fn option_u32(value: Option<u32>) -> TokenStream2 {
    match value {
        Some(value) => {
            let lit = Literal::u32_suffixed(value);
            quote!(::core::option::Option::Some(#lit))
        }
        None => quote!(::core::option::Option::None),
    }
}

fn option_u8(value: Option<u8>) -> TokenStream2 {
    match value {
        Some(value) => {
            let lit = Literal::u8_suffixed(value);
            quote!(::core::option::Option::Some(#lit))
        }
        None => quote!(::core::option::Option::None),
    }
}

fn tup_indices(len: usize) -> impl Iterator<Item = syn::Index> {
    (0..len).map(syn::Index::from)
}

/// Returns the path generated code uses for `rustnx-data`.
///
/// Applications may depend on `rustnx-data` directly or only on the `rustnx` facade (which
/// re-exports it as `rustnx::data`), possibly under a renamed key. Like `proc-macro-crate`,
/// this reads the calling package's `Cargo.toml` to find which one is in scope.
fn data_crate() -> TokenStream2 {
    if std::env::var("CARGO_PKG_NAME").as_deref() == Ok("rustnx-data") {
        // The library declares `extern crate self as rustnx_data`; its tests depend on it.
        return quote!(::rustnx_data);
    }
    match find_dependency() {
        Some(DataDependency::Direct(name)) => {
            let ident = Ident::new(&name, Span::call_site());
            quote!(::#ident)
        }
        Some(DataDependency::Facade(name)) => {
            let ident = Ident::new(&name, Span::call_site());
            quote!(::#ident::data)
        }
        None => quote!(::rustnx_data),
    }
}

enum DataDependency {
    Direct(String),
    Facade(String),
}

fn find_dependency() -> Option<DataDependency> {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
    let manifest = std::fs::read_to_string(std::path::Path::new(&dir).join("Cargo.toml")).ok()?;
    let manifest: toml::Table = manifest.parse().ok()?;

    let mut tables: Vec<&toml::Table> = Vec::new();
    let sections = ["dependencies", "dev-dependencies", "build-dependencies"];
    for section in sections {
        if let Some(table) = manifest.get(section).and_then(toml::Value::as_table) {
            tables.push(table);
        }
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values().filter_map(toml::Value::as_table) {
            for section in sections {
                if let Some(table) = target.get(section).and_then(toml::Value::as_table) {
                    tables.push(table);
                }
            }
        }
    }

    let mut facade = None;
    for table in tables {
        for (key, value) in table {
            let package = value
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key);
            let name = key.replace('-', "_");
            match package {
                "rustnx-data" => return Some(DataDependency::Direct(name)),
                "rustnx" if facade.is_none() => facade = Some(DataDependency::Facade(name)),
                _ => {}
            }
        }
    }
    facade
}

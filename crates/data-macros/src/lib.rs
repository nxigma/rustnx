#![doc = include_str!("../README.md")]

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

/// Derives `rustnx_data::DbValue` and `rustnx_data::Projection` for a single-field newtype
/// struct or a unit enum.
#[proc_macro_derive(DbValue, attributes(db_value))]
pub fn derive_db_value(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_db_value(input) {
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
                row: &#krate::DbRow,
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
                core.check_model_backend()?;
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
    converter: Option<syn::Path>,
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
    ty: Type,
    value_ty: Type,
    column_name: LitStr,
    const_ident: Ident,
    nullable: bool,
    concurrency_token: bool,
    max_length: Option<u32>,
    precision: Option<u8>,
    scale: Option<u8>,
    converter: Option<syn::Path>,
}

struct NavigationField {
    is_option: bool,
    /// `Option<Box<T>>`, for references that would otherwise make the type infinitely sized.
    is_boxed: bool,
    ident: Ident,
    target_ty: Type,
    has_many: bool,
}

struct KeyField {
    ident: Ident,
    ty: Type,
    column_name: LitStr,
    converter: Option<syn::Path>,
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
            let is_option = !has_many && outer_generic(&spec.ty, "Option").is_some();
            let (target_ty, is_boxed) = match outer_generic(target_ty, "Box") {
                Some(inner) if is_option => (inner, true),
                _ => (target_ty, false),
            };
            navigations.push(NavigationField {
                is_option,
                is_boxed,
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
                converter: spec.column.converter.clone(),
            });
        }

        let const_ident = format_ident!(
            "{}",
            ident_name(&spec.ident).to_ascii_uppercase(),
            span = field_span
        );
        mapped.push(MappedField {
            ident: spec.ident,
            ty: spec.ty,
            value_ty,
            column_name,
            const_ident,
            nullable,
            concurrency_token: spec.concurrency_token,
            max_length: spec.column.max_length,
            precision: spec.column.precision,
            scale: spec.column.scale,
            converter: spec.column.converter,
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

    let column_metas = mapped.iter().map(|field| {
        let name = &field.column_name;
        let type_name_ty = &field.value_ty;
        let column_ty = match &field.converter {
            Some(conv) => quote!(#krate::Converted<#conv>),
            None => quote!(#type_name_ty),
        };
        let nullable = field.nullable;
        let max_length = option_u32(field.max_length);
        let precision = option_u8(field.precision);
        let scale = option_u8(field.scale);
        let concurrency_token = field.concurrency_token;
        quote! {
            #krate::ColumnMetadata::new(#name, ::core::any::type_name::<#type_name_ty>())
                .with_column_type(::core::option::Option::Some(
                    <#column_ty as #krate::DbValue>::column_type()
                        .with_max_length(#max_length)
                        .with_precision_scale(#precision, #scale)
                ))
                .with_nullable(#nullable)
                .with_max_length(#max_length)
                .with_precision_scale(#precision, #scale)
                .with_concurrency_token(#concurrency_token)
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
            #krate::RelationMetadata::new(#name, ::core::any::type_name::<#target_ty>(), #kind)
        }
    });

    let key_col_lits: Vec<&LitStr> = keys.iter().map(|key| &key.column_name).collect();
    let key_col_const = &key_col_lits[0];
    let key_idents: Vec<&Ident> = keys.iter().map(|key| &key.ident).collect();
    let key_tys: Vec<&Type> = keys.iter().map(|key| &key.ty).collect();

    let (key_type, key_method, key_value_method, key_values_method) = if keys.len() == 1 {
        let key_type = quote!(#(#key_tys)*);
        let key_method = quote!(self.#(#key_idents)*.clone());
        let key_to_val = match &keys[0].converter {
            Some(conv) => {
                quote!(#krate::DbValue::to_value(&<#conv as #krate::ValueConverter>::to_provider(key)))
            }
            None => quote!(#krate::DbValue::to_value(key)),
        };
        let key_value_method = quote! {
            fn key_value(
                key: &Self::Key,
            ) -> #krate::__private::sea_query::Value {
                #key_to_val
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
        let key_values = tup_indices(keys.len()).zip(keys.iter()).map(|(idx, key)| {
            match &key.converter {
                Some(conv) => {
                    quote!(#krate::DbValue::to_value(&<#conv as #krate::ValueConverter>::to_provider(&key.#idx)))
                }
                None => quote!(#krate::DbValue::to_value(&key.#idx)),
            }
        });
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
        let column_ty = match &field.converter {
            Some(conv) => quote!(#krate::Converted<#conv>),
            None => quote!(#value_ty),
        };
        let column_name = &field.column_name;
        quote! {
            pub const #const_ident: #krate::Column<Self, #column_ty> =
                #krate::Column::new(#column_name);
        }
    });

    let to_value_exprs = mapped.iter().map(|field| {
        let ident = &field.ident;
        match &field.converter {
            Some(conv) if field.nullable => quote! {
                match &self.#ident {
                    ::core::option::Option::Some(__v) => {
                        #krate::DbValue::to_value(&<#conv as #krate::ValueConverter>::to_provider(__v))
                    }
                    ::core::option::Option::None => {
                        <<#conv as #krate::ValueConverter>::Provider as #krate::DbValue>::column_type()
                            .null_value()
                    }
                }
            },
            Some(conv) => quote! {
                #krate::DbValue::to_value(&<#conv as #krate::ValueConverter>::to_provider(&self.#ident))
            },
            None => quote!(#krate::DbValue::to_value(&self.#ident)),
        }
    });

    let from_row_inits = mapped.iter().map(|field| {
        let ident = &field.ident;
        let col = &field.column_name;
        let ty = &field.ty;
        match &field.converter {
            Some(conv) if field.nullable => quote! {
                #ident: if row.is_null(#col)? {
                    ::core::option::Option::None
                } else {
                    ::core::option::Option::Some(
                        <#conv as #krate::ValueConverter>::from_provider(
                            <<#conv as #krate::ValueConverter>::Provider as #krate::DbValue>::from_row(
                                row,
                                #krate::ColumnRef::Name(#col),
                            )?,
                        )?
                    )
                }
            },
            Some(conv) => quote! {
                #ident: <#conv as #krate::ValueConverter>::from_provider(
                    <<#conv as #krate::ValueConverter>::Provider as #krate::DbValue>::from_row(
                        row,
                        #krate::ColumnRef::Name(#col),
                    )?,
                )?
            },
            None => quote! {
                #ident: <#ty as #krate::DbValue>::from_row(row, #krate::ColumnRef::Name(#col))?
            },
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
        let setter_ident = format_ident!(
            "__rustnx_set_{}",
            ident_name(&nav.ident),
            span = nav.ident.span()
        );
        let field = &nav.ident;
        let assign = if nav.has_many {
            quote!(entity.#field = values;)
        } else if nav.is_boxed {
            quote!(entity.#field = values.into_iter().next().map(::std::boxed::Box::new);)
        } else if nav.is_option {
            quote!(entity.#field = values.into_iter().next();)
        } else {
            quote! {
                if let ::core::option::Option::Some(value) = values.into_iter().next() {
                    entity.#field = value;
                }
            }
        };
        quote! {
            pub const #const_ident: #krate::Navigation<Self, #target_ty> =
                #krate::Navigation::with_setter(#name, #kind, Self::#setter_ident);

            #[doc(hidden)]
            #[allow(non_snake_case)]
            fn #setter_ident(entity: &mut Self, values: ::std::vec::Vec<#target_ty>) {
                #assign
            }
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
                ::std::vec![#(#to_value_exprs),*]
            }

            fn from_row(
                row: &#krate::DbRow,
            ) -> #krate::Result<Self> {
                ::core::result::Result::Ok(Self {
                    #(#from_row_inits,)*
                    #(#skipped_defaults),*
                })
            }

            fn metadata() -> #krate::EntityMetadata {
                #krate::EntityMetadata::new(
                    #table_lit,
                    ::std::vec![#(#column_metas),*],
                    #krate::KeyMetadata::new(::std::vec![#(#key_col_lits),*]),
                )
                .with_relations(::std::vec![#(#relations),*])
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
            converter: None,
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
            } else if meta.path.is_ident("converter") {
                if column.converter.is_some() {
                    return Err(meta.error("duplicate `converter` in #[column]"));
                }
                let path: syn::Path = meta.value()?.parse()?;
                column.converter = Some(path);
            } else {
                return Err(meta.error(
                    "unsupported #[column] attribute; expected name, max_length, precision, scale, skip, or converter",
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

#[derive(Clone, Copy)]
enum RenameRule {
    Lowercase,
    Uppercase,
    PascalCase,
    CamelCase,
    SnakeCase,
    ScreamingSnakeCase,
    KebabCase,
}

impl RenameRule {
    fn parse(s: &str, span: Span) -> syn::Result<Self> {
        match s {
            "lowercase" => Ok(Self::Lowercase),
            "UPPERCASE" => Ok(Self::Uppercase),
            "PascalCase" => Ok(Self::PascalCase),
            "camelCase" => Ok(Self::CamelCase),
            "snake_case" => Ok(Self::SnakeCase),
            "SCREAMING_SNAKE_CASE" => Ok(Self::ScreamingSnakeCase),
            "kebab-case" => Ok(Self::KebabCase),
            other => Err(syn::Error::new(
                span,
                format!(
                    "unsupported rename_all `{other}`; expected lowercase, UPPERCASE, PascalCase, camelCase, snake_case, SCREAMING_SNAKE_CASE, or kebab-case"
                ),
            )),
        }
    }

    fn apply(self, variant: &str) -> String {
        let words = split_pascal_words(variant);
        match self {
            Self::Lowercase => variant.to_ascii_lowercase(),
            Self::Uppercase => variant.to_ascii_uppercase(),
            Self::PascalCase => variant.to_string(),
            Self::CamelCase => {
                let mut out = String::new();
                for (idx, word) in words.iter().enumerate() {
                    if idx == 0 {
                        out.push_str(&word.to_ascii_lowercase());
                    } else {
                        out.push_str(&capitalize(word));
                    }
                }
                out
            }
            Self::SnakeCase => words
                .iter()
                .map(|w| w.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join("_"),
            Self::ScreamingSnakeCase => words
                .iter()
                .map(|w| w.to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join("_"),
            Self::KebabCase => words
                .iter()
                .map(|w| w.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join("-"),
        }
    }
}

fn split_pascal_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in input.chars() {
        if ch.is_ascii_uppercase() && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => {
            let mut s = first.to_ascii_uppercase().to_string();
            s.push_str(&chars.as_str().to_ascii_lowercase());
            s
        }
        None => String::new(),
    }
}

fn expand_db_value(input: DeriveInput) -> syn::Result<TokenStream2> {
    let krate = data_crate();
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            input.generics.span(),
            "generic types are not supported by #[derive(DbValue)]",
        ));
    }
    let ident = &input.ident;

    match &input.data {
        Data::Struct(data) => {
            let (access, construct, inner_ty) = match &data.fields {
                Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                    let ty = &fields.unnamed[0].ty;
                    (quote!(&self.0), quote!(Self), ty)
                }
                Fields::Named(fields) if fields.named.len() == 1 => {
                    let field_ident = fields.named[0]
                        .ident
                        .as_ref()
                        .expect("named field has ident");
                    let ty = &fields.named[0].ty;
                    (
                        quote!(&self.#field_ident),
                        quote!(|v| Self { #field_ident: v }),
                        ty,
                    )
                }
                _ => {
                    return Err(syn::Error::new(
                        input.ident.span(),
                        "#[derive(DbValue)] on structs requires a single-field newtype struct",
                    ));
                }
            };

            Ok(quote! {
                impl #krate::DbValue for #ident {
                    fn to_value(&self) -> #krate::__private::sea_query::Value {
                        <#inner_ty as #krate::DbValue>::to_value(#access)
                    }

                    fn from_row(
                        row: &#krate::DbRow,
                        column: #krate::ColumnRef<'_>,
                    ) -> #krate::Result<Self> {
                        <#inner_ty as #krate::DbValue>::from_row(row, column).map(#construct)
                    }

                    fn column_type() -> #krate::ColumnType {
                        <#inner_ty as #krate::DbValue>::column_type()
                    }
                }

                impl #krate::Projection for #ident {
                    const COLUMN_COUNT: usize = 1;

                    fn from_projected_row(
                        row: &#krate::DbRow,
                        offset: usize,
                    ) -> #krate::Result<Self> {
                        <Self as #krate::DbValue>::from_row(row, #krate::ColumnRef::Index(offset))
                    }
                }

                impl #krate::ColumnInput for #ident {
                    type Input = Self;

                    fn input_to_value(input: Self) -> #krate::__private::sea_query::Value {
                        #krate::DbValue::to_value(&input)
                    }
                }
            })
        }
        Data::Enum(data) => {
            let mut rename_all: Option<RenameRule> = None;
            let mut repr_ty: Option<Type> = None;

            for attr in &input.attrs {
                if !attr.path().is_ident("db_value") {
                    continue;
                }
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("rename_all") {
                        if rename_all.is_some() {
                            return Err(meta.error("duplicate `rename_all` in #[db_value]"));
                        }
                        let lit: LitStr = meta.value()?.parse()?;
                        rename_all = Some(RenameRule::parse(&lit.value(), lit.span())?);
                    } else if meta.path.is_ident("repr") {
                        if repr_ty.is_some() {
                            return Err(meta.error("duplicate `repr` in #[db_value]"));
                        }
                        let ty: Type = meta.value()?.parse()?;
                        let valid = matches!(
                            &ty,
                            Type::Path(tp) if tp.qself.is_none()
                                && tp.path.segments.len() == 1
                                && matches!(
                                    tp.path.segments[0].ident.to_string().as_str(),
                                    "i16" | "i32" | "i64"
                                )
                        );
                        if !valid {
                            return Err(syn::Error::new_spanned(
                                &ty,
                                "unsupported #[db_value(repr = ...)]; expected i16, i32, or i64",
                            ));
                        }
                        repr_ty = Some(ty);
                    } else {
                        return Err(meta.error(
                            "unsupported #[db_value] attribute; expected rename_all or repr",
                        ));
                    }
                    Ok(())
                })?;
            }

            if repr_ty.is_some() && rename_all.is_some() {
                return Err(syn::Error::new(
                    input.ident.span(),
                    "#[db_value(repr = ...)] cannot be combined with rename_all",
                ));
            }

            if data.variants.is_empty() {
                return Err(syn::Error::new(
                    input.ident.span(),
                    "#[derive(DbValue)] requires at least one enum variant",
                ));
            }

            let mut variant_idents = Vec::with_capacity(data.variants.len());
            let mut variant_names = Vec::with_capacity(data.variants.len());

            for variant in &data.variants {
                if !matches!(variant.fields, Fields::Unit) {
                    return Err(syn::Error::new(
                        variant.ident.span(),
                        "#[derive(DbValue)] on enums supports unit variants only",
                    ));
                }
                let mut explicit_rename: Option<LitStr> = None;
                for attr in &variant.attrs {
                    if !attr.path().is_ident("db_value") {
                        continue;
                    }
                    attr.parse_nested_meta(|meta| {
                        if meta.path.is_ident("rename") {
                            if explicit_rename.is_some() {
                                return Err(meta.error("duplicate `rename` in #[db_value]"));
                            }
                            let lit: LitStr = meta.value()?.parse()?;
                            explicit_rename = Some(lit);
                            Ok(())
                        } else {
                            Err(meta.error(
                                "unsupported #[db_value] variant attribute; expected rename",
                            ))
                        }
                    })?;
                }
                if repr_ty.is_some() && explicit_rename.is_some() {
                    return Err(syn::Error::new(
                        variant.ident.span(),
                        "#[db_value(rename = ...)] cannot be used with #[db_value(repr = ...)]",
                    ));
                }
                let name_lit = match explicit_rename {
                    Some(lit) => lit,
                    None => {
                        let raw = variant.ident.to_string();
                        let renamed = match rename_all {
                            Some(rule) => rule.apply(&raw),
                            None => raw,
                        };
                        LitStr::new(&renamed, variant.ident.span())
                    }
                };
                variant_idents.push(&variant.ident);
                variant_names.push(name_lit);
            }

            let enum_name = ident.to_string();
            let db_value_impl = if let Some(repr) = repr_ty {
                quote! {
                    impl #krate::DbValue for #ident {
                        fn to_value(&self) -> #krate::__private::sea_query::Value {
                            let __disc: #repr = match self {
                                #(Self::#variant_idents => Self::#variant_idents as #repr,)*
                            };
                            <#repr as #krate::DbValue>::to_value(&__disc)
                        }

                        fn from_row(
                            row: &#krate::DbRow,
                            column: #krate::ColumnRef<'_>,
                        ) -> #krate::Result<Self> {
                            let __disc = <#repr as #krate::DbValue>::from_row(row, column)?;
                            match __disc {
                                #(__x if __x == Self::#variant_idents as #repr => ::core::result::Result::Ok(Self::#variant_idents),)*
                                __other => ::core::result::Result::Err(#krate::DataError::Database(
                                    #krate::__private::sqlx::Error::ColumnDecode {
                                        index: ::std::format!("{column:?}"),
                                        source: ::std::format!(
                                            "invalid integer value `{__other}` for enum `{}`",
                                            #enum_name
                                        )
                                        .into(),
                                    },
                                )),
                            }
                        }

                        fn column_type() -> #krate::ColumnType {
                            <#repr as #krate::DbValue>::column_type()
                        }
                    }
                }
            } else {
                quote! {
                    impl #krate::DbValue for #ident {
                        fn to_value(&self) -> #krate::__private::sea_query::Value {
                            let __label: &'static str = match self {
                                #(Self::#variant_idents => #variant_names,)*
                            };
                            #krate::__private::sea_query::Value::String(::core::option::Option::Some(
                                ::std::boxed::Box::new(__label.to_string()),
                            ))
                        }

                        fn from_row(
                            row: &#krate::DbRow,
                            column: #krate::ColumnRef<'_>,
                        ) -> #krate::Result<Self> {
                            let __label = <::std::string::String as #krate::DbValue>::from_row(row, column)?;
                            match __label.as_str() {
                                #(#variant_names => ::core::result::Result::Ok(Self::#variant_idents),)*
                                __other => ::core::result::Result::Err(#krate::DataError::Database(
                                    #krate::__private::sqlx::Error::ColumnDecode {
                                        index: ::std::format!("{column:?}"),
                                        source: ::std::format!(
                                            "invalid string value `{__other}` for enum `{}`",
                                            #enum_name
                                        )
                                        .into(),
                                    },
                                )),
                            }
                        }

                        fn column_type() -> #krate::ColumnType {
                            #krate::ColumnType::String(::core::option::Option::None)
                        }
                    }
                }
            };

            Ok(quote! {
                #db_value_impl

                impl #krate::Projection for #ident {
                    const COLUMN_COUNT: usize = 1;

                    fn from_projected_row(
                        row: &#krate::DbRow,
                        offset: usize,
                    ) -> #krate::Result<Self> {
                        <Self as #krate::DbValue>::from_row(row, #krate::ColumnRef::Index(offset))
                    }
                }

                impl #krate::ColumnInput for #ident {
                    type Input = Self;

                    fn input_to_value(input: Self) -> #krate::__private::sea_query::Value {
                        #krate::DbValue::to_value(&input)
                    }
                }
            })
        }
        Data::Union(_) => Err(syn::Error::new(
            input.ident.span(),
            "#[derive(DbValue)] does not support unions",
        )),
    }
}

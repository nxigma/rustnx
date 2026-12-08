use std::any::Any;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, RwLock};

use http::{HeaderValue, StatusCode, header};
use rustnx_hosting::CancellationToken;
use rustnx_web::{
    EndpointHandler, FromBody, FromHeader, FromQuery, FromRequest, FromRoute, FromServices,
    FromServicesArc, RequestContext, RouteGroup, RouteHandlerBuilder, WebApplication, WebBody,
    WebError, WebResponse, WebResult,
};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;

use crate::docs_override::OpenApiEndpointDocs;
use crate::document::OpenApiDocument;
use crate::error::Result;
use crate::generator::{
    DOCS_METADATA_KEY, EXCLUDE_METADATA_KEY, export_openapi_document, generate_openapi_document,
    serialize_document,
};
use crate::options::{OpenApiEndpointSlot, OpenApiOptions, OpenApiSlotStore};
use crate::registry::OpenApiSchemaEntry;

/// Default endpoint path used by [`OpenApiWebApplicationExt::map_openapi`].
pub const DEFAULT_OPENAPI_PATH: &str = "/openapi/v1.json";

#[derive(Clone, Copy)]
struct OpenApiStartupMarker;

/// Trait implemented by extractors whose schema can be introspected for OpenAPI 3.1.
pub trait OpenApiFromRequest: FromRequest {
    fn openapi_schema_entry() -> Option<OpenApiSchemaEntry> {
        None
    }
}

impl OpenApiFromRequest for RequestContext {}
impl OpenApiFromRequest for CancellationToken {}

#[cfg(feature = "auth")]
impl OpenApiFromRequest for rustnx_auth::FromUser {}

impl<T> OpenApiFromRequest for FromBody<T>
where
    T: DeserializeOwned + JsonSchema + 'static,
{
    fn openapi_schema_entry() -> Option<OpenApiSchemaEntry> {
        Some(OpenApiSchemaEntry::of::<T>())
    }
}

impl<T> OpenApiFromRequest for FromQuery<T>
where
    T: DeserializeOwned + JsonSchema + 'static,
{
    fn openapi_schema_entry() -> Option<OpenApiSchemaEntry> {
        Some(OpenApiSchemaEntry::of::<T>())
    }
}

impl<T> OpenApiFromRequest for FromRoute<T>
where
    T: DeserializeOwned + JsonSchema + 'static,
{
    fn openapi_schema_entry() -> Option<OpenApiSchemaEntry> {
        Some(OpenApiSchemaEntry::of::<T>())
    }
}

impl<T> OpenApiFromRequest for FromHeader<T>
where
    T: DeserializeOwned + JsonSchema + 'static,
{
    fn openapi_schema_entry() -> Option<OpenApiSchemaEntry> {
        Some(OpenApiSchemaEntry::of::<T>())
    }
}

impl<T> OpenApiFromRequest for FromServices<T> where T: Any + Send + Sync + 'static {}

impl<T> OpenApiFromRequest for FromServicesArc<T> where T: ?Sized + Send + Sync + 'static {}

/// Endpoint handler trait extending [`EndpointHandler`] with automatic schema capture for `api_*`.
pub trait OpenApiEndpointHandler<Args>: EndpointHandler<Args> {
    fn attach_openapi_schemas(builder: &mut RouteHandlerBuilder<'_>);
}

impl<F, Fut, Res> OpenApiEndpointHandler<()> for F
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Res> + Send + 'static,
    Res: rustnx_web::IntoResponse,
{
    fn attach_openapi_schemas(_builder: &mut RouteHandlerBuilder<'_>) {}
}

macro_rules! impl_openapi_endpoint_handler {
    ($($ty:ident),+) => {
        impl<F, Fut, Res, $($ty),+> OpenApiEndpointHandler<($($ty,)+)> for F
        where
            F: Fn($($ty),+) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Res> + Send + 'static,
            Res: rustnx_web::IntoResponse,
            $($ty: OpenApiFromRequest + Any + Send + Sync + 'static),+
        {
            fn attach_openapi_schemas(builder: &mut RouteHandlerBuilder<'_>) {
                $(
                    if let Some(entry) = $ty::openapi_schema_entry() {
                        builder.with_metadata(entry.metadata_key(), entry);
                    }
                )+
            }
        }
    };
}

impl_openapi_endpoint_handler!(T1);
impl_openapi_endpoint_handler!(T1, T2);
impl_openapi_endpoint_handler!(T1, T2, T3);
impl_openapi_endpoint_handler!(T1, T2, T3, T4);
impl_openapi_endpoint_handler!(T1, T2, T3, T4, T5);
impl_openapi_endpoint_handler!(T1, T2, T3, T4, T5, T6);
impl_openapi_endpoint_handler!(T1, T2, T3, T4, T5, T6, T7);
impl_openapi_endpoint_handler!(T1, T2, T3, T4, T5, T6, T7, T8);

/// OpenAPI extensions on [`WebApplication`] for `api_*` route registration, document
/// generation, endpoint mapping (`map_openapi`), and file export (`export_openapi`).
pub trait OpenApiWebApplicationExt {
    fn api_get<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_head<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_post<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_put<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_patch<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_delete<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_options<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn generate_openapi(&self) -> Result<OpenApiDocument>;

    fn generate_openapi_with(&self, options: &OpenApiOptions) -> Result<OpenApiDocument>;

    fn map_openapi(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>>;

    fn map_openapi_with(
        &mut self,
        path: &str,
        options: OpenApiOptions,
    ) -> WebResult<RouteHandlerBuilder<'_>>;

    fn export_openapi(&self, output_path: impl AsRef<Path>) -> Result<()>;

    fn export_openapi_with(
        &self,
        output_path: impl AsRef<Path>,
        options: &OpenApiOptions,
    ) -> Result<()>;

    fn export_openapi_strict(&self, output_path: impl AsRef<Path>) -> Result<()>;
}

impl OpenApiWebApplicationExt for WebApplication {
    fn api_get<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_get(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_head<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_head(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_post<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_post(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_put<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_put(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_patch<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_patch(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_delete<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_delete(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_options<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_options(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn generate_openapi(&self) -> Result<OpenApiDocument> {
        let options = resolve_app_options(self, None);
        generate_openapi_document(self, &options)
    }

    fn generate_openapi_with(&self, options: &OpenApiOptions) -> Result<OpenApiDocument> {
        let merged = resolve_app_options(self, Some(options));
        generate_openapi_document(self, &merged)
    }

    fn map_openapi(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>> {
        register_openapi_route(self, path, None)
    }

    fn map_openapi_with(
        &mut self,
        path: &str,
        options: OpenApiOptions,
    ) -> WebResult<RouteHandlerBuilder<'_>> {
        register_openapi_route(self, path, Some(options))
    }

    fn export_openapi(&self, output_path: impl AsRef<Path>) -> Result<()> {
        let options = resolve_app_options(self, None);
        export_openapi_document(self, output_path, &options)
    }

    fn export_openapi_with(
        &self,
        output_path: impl AsRef<Path>,
        options: &OpenApiOptions,
    ) -> Result<()> {
        let merged = resolve_app_options(self, Some(options));
        export_openapi_document(self, output_path, &merged)
    }

    fn export_openapi_strict(&self, output_path: impl AsRef<Path>) -> Result<()> {
        let mut options = resolve_app_options(self, None);
        options.strict = true;
        export_openapi_document(self, output_path, &options)
    }
}

/// OpenAPI extensions on [`RouteGroup`].
pub trait OpenApiRouteGroupExt {
    fn api_get<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_head<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_post<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_put<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_patch<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_delete<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn api_options<H, Args>(
        &mut self,
        path: &str,
        handler: H,
    ) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>;

    fn produces_json<T: JsonSchema + 'static>(&mut self, status: StatusCode) -> &mut Self;

    fn produces_with<T: JsonSchema + 'static>(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self;

    fn exclude_from_openapi(&mut self) -> &mut Self;
}

impl OpenApiRouteGroupExt for RouteGroup<'_> {
    fn api_get<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_get(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_head<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_head(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_post<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_post(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_put<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_put(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_patch<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_patch(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_delete<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_delete(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn api_options<H, Args>(&mut self, path: &str, handler: H) -> WebResult<RouteHandlerBuilder<'_>>
    where
        H: OpenApiEndpointHandler<Args>,
    {
        let mut builder = self.map_options(path, handler)?;
        H::attach_openapi_schemas(&mut builder);
        Ok(builder)
    }

    fn produces_json<T: JsonSchema + 'static>(&mut self, status: StatusCode) -> &mut Self {
        self.produces_with::<T>(status, "application/json")
    }

    fn produces_with<T: JsonSchema + 'static>(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        let entry = OpenApiSchemaEntry::of::<T>();
        self.produces_typed::<T>(status, content_type)
            .with_metadata(entry.metadata_key(), entry)
    }

    fn exclude_from_openapi(&mut self) -> &mut Self {
        self.with_metadata(EXCLUDE_METADATA_KEY, true)
    }
}

/// OpenAPI extensions on [`RouteHandlerBuilder`].
pub trait OpenApiRouteExt {
    fn accepts_json<T: JsonSchema + 'static>(&mut self) -> &mut Self;

    fn accepts_with<T: JsonSchema + 'static>(
        &mut self,
        content_type: impl Into<String>,
    ) -> &mut Self;

    fn produces_json<T: JsonSchema + 'static>(&mut self, status: StatusCode) -> &mut Self;

    fn produces_with<T: JsonSchema + 'static>(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self;

    fn with_openapi_docs(&mut self, docs: OpenApiEndpointDocs) -> &mut Self;

    fn exclude_from_openapi(&mut self) -> &mut Self;
}

impl OpenApiRouteExt for RouteHandlerBuilder<'_> {
    fn accepts_json<T: JsonSchema + 'static>(&mut self) -> &mut Self {
        self.accepts_with::<T>("application/json")
    }

    fn accepts_with<T: JsonSchema + 'static>(
        &mut self,
        content_type: impl Into<String>,
    ) -> &mut Self {
        let entry = OpenApiSchemaEntry::of::<T>();
        self.accepts::<T>(content_type)
            .with_metadata(entry.metadata_key(), entry)
    }

    fn produces_json<T: JsonSchema + 'static>(&mut self, status: StatusCode) -> &mut Self {
        self.produces_with::<T>(status, "application/json")
    }

    fn produces_with<T: JsonSchema + 'static>(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        let entry = OpenApiSchemaEntry::of::<T>();
        self.produces_typed::<T>(status, content_type)
            .with_metadata(entry.metadata_key(), entry)
    }

    fn with_openapi_docs(&mut self, docs: OpenApiEndpointDocs) -> &mut Self {
        self.with_metadata(DOCS_METADATA_KEY, docs)
    }

    fn exclude_from_openapi(&mut self) -> &mut Self {
        self.with_metadata(EXCLUDE_METADATA_KEY, true)
    }
}

fn resolve_app_options(app: &WebApplication, explicit: Option<&OpenApiOptions>) -> OpenApiOptions {
    let di_options = app.services().get::<OpenApiOptions>().ok();
    match (di_options, explicit) {
        (Some(base), Some(over)) => base.merged_with(over),
        (Some(base), None) => (*base).clone(),
        (None, Some(over)) => over.clone(),
        (None, None) => OpenApiOptions::default(),
    }
}

fn register_openapi_route<'a>(
    app: &'a mut WebApplication,
    path: &str,
    explicit_options: Option<OpenApiOptions>,
) -> WebResult<RouteHandlerBuilder<'a>> {
    let cache: Arc<RwLock<Option<String>>> = Arc::new(RwLock::new(None));
    let slot = OpenApiEndpointSlot {
        cache: cache.clone(),
        explicit_options: explicit_options.clone(),
    };

    if let Ok(store) = app.services().get::<OpenApiSlotStore>() {
        if let Ok(mut guard) = store.slots.lock() {
            guard.push(slot.clone());
        }
        app.register_startup_check::<OpenApiStartupMarker, _>(move |app| {
            let slots = app
                .services()
                .get::<OpenApiSlotStore>()
                .ok()
                .and_then(|s| s.slots.lock().ok().map(|g| g.clone()))
                .unwrap_or_default();
            for item in slots {
                refresh_slot(app, &item)?;
            }
            Ok(())
        });
    } else {
        let single_slot = slot.clone();
        app.register_startup_check::<OpenApiStartupMarker, _>(move |app| {
            refresh_slot(app, &single_slot)
        });
    }

    // Eagerly populate when routes already exist and document builds cleanly (convenient for tests
    // invoking `app.handle(...)` directly without calling `app.validate()`). Startup check still
    // refreshes after all routes are registered and surfaces strict/conflict errors.
    let _ = refresh_slot(app, &slot);

    let read_cache = cache.clone();
    let mut builder = app.map_get(path, move || {
        let read_cache = read_cache.clone();
        async move {
            let guard = read_cache.read().map_err(|_| {
                WebError::Internal("OpenAPI document cache lock poisoned".to_string())
            })?;
            match guard.as_deref() {
                Some(json_body) => {
                    let mut response = WebResponse::new(WebBody::from_bytes(json_body.to_owned()));
                    *response.status_mut() = StatusCode::OK;
                    response.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json; charset=utf-8"),
                    );
                    Ok(response)
                }
                None => Err(WebError::Internal(
                    "OpenAPI document has not been generated yet; ensure routes are registered and call validate()/start_host()"
                        .to_string(),
                )),
            }
        }
    })?;
    builder.with_metadata(EXCLUDE_METADATA_KEY, true);
    Ok(builder)
}

fn refresh_slot(app: &WebApplication, slot: &OpenApiEndpointSlot) -> WebResult<()> {
    let options = resolve_app_options(app, slot.explicit_options.as_ref());
    let json_body =
        serialize_document(app, &options).map_err(|err| WebError::Internal(err.to_string()))?;
    let mut guard = slot
        .cache
        .write()
        .map_err(|_| WebError::Internal("OpenAPI document cache lock poisoned".to_string()))?;
    *guard = Some(json_body);
    Ok(())
}

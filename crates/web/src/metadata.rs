use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use http::StatusCode;

use crate::antiforgery::AntiforgeryEndpointMetadata;
use crate::app::WebApplication;
use crate::cors::CorsEndpointMetadata;
use crate::error::{WebError, WebResult};
use crate::filter::{
    EndpointFilter, EndpointFilterContext, EndpointFilterRegistration, FilterNext,
};
pub use crate::problem::{PROBLEM_JSON_CONTENT_TYPE, ProblemDetails};
use crate::rate_limit::RateLimitEndpointMetadata;
use crate::response::WebResponse;
use crate::router::RouteId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaMetadata {
    type_id: Option<TypeId>,
    name: String,
}

impl SchemaMetadata {
    pub fn of<T: 'static>() -> Self {
        Self {
            type_id: Some(TypeId::of::<T>()),
            name: std::any::type_name::<T>().to_string(),
        }
    }

    pub fn named(name: impl Into<String>) -> Self {
        Self {
            type_id: None,
            name: name.into(),
        }
    }

    pub fn type_id(&self) -> Option<TypeId> {
        self.type_id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is<T: 'static>(&self) -> bool {
        self.type_id == Some(TypeId::of::<T>())
    }
}

#[derive(Clone)]
pub struct MetadataValue(Arc<dyn Any + Send + Sync>);

impl MetadataValue {
    pub fn new<T>(value: T) -> Self
    where
        T: Any + Send + Sync + 'static,
    {
        Self(Arc::new(value))
    }

    pub fn downcast_ref<T>(&self) -> Option<&T>
    where
        T: Any,
    {
        self.0.downcast_ref::<T>()
    }
}

impl fmt::Debug for MetadataValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MetadataValue(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterSource {
    Route,
    Query,
    Header,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptsMetadata {
    pub(crate) content_type: String,
    pub(crate) schema: SchemaMetadata,
}

impl AcceptsMetadata {
    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    pub fn schema(&self) -> &SchemaMetadata {
        &self.schema
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestBindingMetadata {
    pub(crate) source: ParameterSource,
    pub(crate) schema: SchemaMetadata,
}

impl RequestBindingMetadata {
    pub fn source(&self) -> ParameterSource {
        self.source
    }

    pub fn schema(&self) -> &SchemaMetadata {
        &self.schema
    }
}

#[derive(Clone, Debug, Default)]
pub struct RouteMetadata {
    pub(crate) name: Option<String>,
    pub(crate) summary: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) accepts: Option<AcceptsMetadata>,
    pub(crate) bindings: Vec<RequestBindingMetadata>,
    pub(crate) produces: Vec<ProducesMetadata>,
    pub(crate) custom: HashMap<String, MetadataValue>,
    pub(crate) typed: HashMap<TypeId, MetadataValue>,
}

impl RouteMetadata {
    pub(crate) fn add_tag(&mut self, tag: impl Into<String>) {
        push_unique_tag(&mut self.tags, tag);
    }

    pub(crate) fn add_produces(&mut self, produces: ProducesMetadata) {
        if self
            .produces
            .iter()
            .any(|existing| subsumes(existing, &produces))
        {
            return;
        }

        self.produces
            .retain(|existing| !subsumes(&produces, existing));

        self.produces.push(produces);
    }

    pub(crate) fn insert_metadata_value(&mut self, key: String, value: MetadataValue) {
        self.custom.insert(key, value);
    }

    pub(crate) fn insert_typed_metadata_value(&mut self, type_id: TypeId, value: MetadataValue) {
        self.typed.insert(type_id, value);
    }

    pub(crate) fn insert_metadata<T>(&mut self, key: impl Into<String>, value: T)
    where
        T: Any + Send + Sync + 'static,
    {
        self.insert_metadata_value(key.into(), MetadataValue::new(value));
    }

    pub(crate) fn insert_metadata_map<I, K, T>(&mut self, entries: I)
    where
        I: IntoIterator<Item = (K, T)>,
        K: Into<String>,
        T: Any + Send + Sync + 'static,
    {
        for (key, value) in entries {
            self.insert_metadata(key, value);
        }
    }

    pub(crate) fn insert_typed_metadata<T>(&mut self, value: T)
    where
        T: Any + Send + Sync + 'static,
    {
        self.insert_typed_metadata_value(TypeId::of::<T>(), MetadataValue::new(value));
    }

    pub(crate) fn set_body_binding(&mut self, accepts: AcceptsMetadata) -> WebResult<()> {
        if self.accepts.is_some() {
            return Err(WebError::Internal(
                "endpoint cannot bind the request body more than once".to_string(),
            ));
        }

        self.accepts = Some(accepts);
        Ok(())
    }

    pub(crate) fn add_binding(&mut self, binding: RequestBindingMetadata) {
        self.bindings.push(binding);
    }

    pub(crate) fn apply_defaults_from(&mut self, parent: &RouteMetadata) {
        if self.summary.is_none() {
            self.summary = parent.summary.clone();
        }

        if self.description.is_none() {
            self.description = parent.description.clone();
        }

        for tag in &parent.tags {
            self.add_tag(tag.clone());
        }

        for produces in &parent.produces {
            self.add_produces(produces.clone());
        }

        for (key, value) in &parent.custom {
            self.custom
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }

        for (type_id, value) in &parent.typed {
            self.typed.entry(*type_id).or_insert_with(|| value.clone());
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    pub fn accepts(&self) -> Option<&AcceptsMetadata> {
        self.accepts.as_ref()
    }

    pub fn bindings(&self) -> &[RequestBindingMetadata] {
        &self.bindings
    }

    pub fn produces(&self) -> &[ProducesMetadata] {
        &self.produces
    }

    pub fn get_metadata<T>(&self, key: &str) -> Option<&T>
    where
        T: Any,
    {
        self.custom.get(key)?.downcast_ref()
    }

    pub fn custom_metadata(&self) -> &HashMap<String, MetadataValue> {
        &self.custom
    }

    pub fn get_typed_metadata<T>(&self) -> Option<&T>
    where
        T: Any + 'static,
    {
        self.typed.get(&TypeId::of::<T>())?.downcast_ref()
    }

    pub fn typed_metadata(&self) -> &HashMap<TypeId, MetadataValue> {
        &self.typed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducesMetadata {
    pub(crate) status: StatusCode,
    pub(crate) content_type: Option<String>,
    pub(crate) schema: Option<SchemaMetadata>,
}

impl ProducesMetadata {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    pub fn schema(&self) -> Option<&SchemaMetadata> {
        self.schema.as_ref()
    }
}

fn subsumes(specific: &ProducesMetadata, general: &ProducesMetadata) -> bool {
    if specific.status != general.status {
        return false;
    }

    let content_type_matches = match (&specific.content_type, &general.content_type) {
        (_, None) => true,
        (Some(a), Some(b)) => a == b,
        (None, Some(_)) => false,
    };

    let schema_matches = match (&specific.schema, &general.schema) {
        (_, None) => true,
        (Some(a), Some(b)) => a == b,
        (None, Some(_)) => false,
    };

    content_type_matches && schema_matches
}

pub struct RouteHandlerBuilder<'a> {
    app: &'a mut WebApplication,
    id: RouteId,
    extra_ids: Vec<RouteId>,
}

/// Per-endpoint override of [`HttpServerOptions::max_body_size_bytes`](crate::app::HttpServerOptions::max_body_size_bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodySizeLimitMetadata {
    pub max_bytes: usize,
}

impl<'a> RouteHandlerBuilder<'a> {
    pub(crate) fn new(app: &'a mut WebApplication, id: RouteId) -> Self {
        Self {
            app,
            id,
            extra_ids: Vec::new(),
        }
    }

    pub(crate) fn with_extra_ids(mut self, extra_ids: Vec<RouteId>) -> Self {
        self.extra_ids = extra_ids;
        self
    }

    pub(crate) fn id(&self) -> &RouteId {
        &self.id
    }

    fn for_each_route_id(&mut self, mut apply: impl FnMut(&mut WebApplication, &RouteId)) {
        apply(self.app, &self.id);
        for extra_id in &self.extra_ids {
            apply(self.app, extra_id);
        }
    }

    pub fn metadata(&self) -> &RouteMetadata {
        self.app.metadata_by_id(&self.id)
    }

    pub fn with_name(&mut self, name: impl Into<String>) -> WebResult<&mut Self> {
        let name = name.into();

        if self.app.route_name_in_use(&name, &self.id) {
            return Err(WebError::Internal(format!(
                "duplicate endpoint name: {name}"
            )));
        }

        self.app.metadata_mut(&self.id).name = Some(name);
        Ok(self)
    }

    pub fn with_summary(&mut self, summary: impl Into<String>) -> &mut Self {
        let summary = summary.into();
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).summary = Some(summary.clone());
        });
        self
    }

    pub fn with_description(&mut self, description: impl Into<String>) -> &mut Self {
        let description = description.into();
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).description = Some(description.clone());
        });
        self
    }

    pub fn with_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        let tag = tag.into();
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).add_tag(tag.clone());
        });
        self
    }

    pub fn with_tags<I, S>(&mut self, tags: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let tags: Vec<String> = tags.into_iter().map(Into::into).collect();
        self.for_each_route_id(|app, id| {
            let metadata = app.metadata_mut(id);
            for tag in &tags {
                metadata.add_tag(tag.clone());
            }
        });
        self
    }

    pub fn with_metadata<T>(&mut self, key: impl Into<String>, value: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        let key = key.into();
        let value = MetadataValue::new(value);
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id)
                .insert_metadata_value(key.clone(), value.clone());
        });
        self
    }

    pub fn with_metadata_map<I, K, T>(&mut self, entries: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, T)>,
        K: Into<String>,
        T: Any + Send + Sync + 'static,
    {
        let entries: Vec<(String, MetadataValue)> = entries
            .into_iter()
            .map(|(key, value)| (key.into(), MetadataValue::new(value)))
            .collect();
        self.for_each_route_id(|app, id| {
            let metadata = app.metadata_mut(id);
            for (key, value) in &entries {
                metadata.insert_metadata_value(key.clone(), value.clone());
            }
        });
        self
    }

    pub fn with_typed_metadata<T>(&mut self, value: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        let type_id = TypeId::of::<T>();
        let value = MetadataValue::new(value);
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id)
                .insert_typed_metadata_value(type_id, value.clone());
        });
        self
    }

    pub fn produces(&mut self, status: StatusCode) -> &mut Self {
        let produces = ProducesMetadata {
            status,
            content_type: None,
            schema: None,
        };
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).add_produces(produces.clone());
        });
        self
    }

    pub fn produces_with_content_type(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        let produces = ProducesMetadata {
            status,
            content_type: Some(content_type.into()),
            schema: None,
        };
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).add_produces(produces.clone());
        });
        self
    }

    pub fn produces_schema<T: 'static>(&mut self, status: StatusCode) -> &mut Self {
        let produces = ProducesMetadata {
            status,
            content_type: None,
            schema: Some(SchemaMetadata::of::<T>()),
        };
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).add_produces(produces.clone());
        });
        self
    }

    pub fn produces_typed<T: 'static>(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        let produces = ProducesMetadata {
            status,
            content_type: Some(content_type.into()),
            schema: Some(SchemaMetadata::of::<T>()),
        };
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).add_produces(produces.clone());
        });
        self
    }

    pub fn produces_problem(&mut self, status: StatusCode) -> &mut Self {
        self.produces_typed::<ProblemDetails>(status, PROBLEM_JSON_CONTENT_TYPE)
    }

    pub fn accepts<T: 'static>(&mut self, content_type: impl Into<String>) -> &mut Self {
        let accepts = AcceptsMetadata {
            content_type: content_type.into(),
            schema: SchemaMetadata::of::<T>(),
        };
        self.for_each_route_id(|app, id| {
            app.metadata_mut(id).accepts = Some(accepts.clone());
        });
        self
    }

    pub fn add_endpoint_filter<F, Fut>(&mut self, filter: F) -> &mut Self
    where
        F: Fn(EndpointFilterContext, FilterNext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        let registration = EndpointFilterRegistration::from_fn(filter);
        self.for_each_route_id(|app, id| {
            app.add_route_filter(id, registration.clone());
        });
        self
    }

    pub fn add_endpoint_filter_instance<F>(&mut self, filter: F) -> &mut Self
    where
        F: EndpointFilter,
    {
        let registration = EndpointFilterRegistration::from_instance(filter);
        self.for_each_route_id(|app, id| {
            app.add_route_filter(id, registration.clone());
        });
        self
    }

    pub fn add_endpoint_filter_service<F>(&mut self) -> &mut Self
    where
        F: EndpointFilter,
    {
        let registration = EndpointFilterRegistration::from_service::<F>();
        self.for_each_route_id(|app, id| {
            app.add_route_filter(id, registration.clone());
        });
        self
    }

    pub fn with_max_body_size_bytes(&mut self, max_bytes: usize) -> &mut Self {
        self.with_typed_metadata(BodySizeLimitMetadata { max_bytes })
    }

    pub fn require_cors(&mut self) -> &mut Self {
        self.with_typed_metadata(CorsEndpointMetadata::Enabled(None))
    }

    pub fn require_cors_policy(&mut self, policy_name: impl Into<String>) -> &mut Self {
        self.with_typed_metadata(CorsEndpointMetadata::Enabled(Some(policy_name.into())))
    }

    pub fn disable_cors(&mut self) -> &mut Self {
        self.with_typed_metadata(CorsEndpointMetadata::Disabled)
    }

    pub fn require_rate_limiting(&mut self) -> &mut Self {
        self.with_typed_metadata(RateLimitEndpointMetadata::Enabled(None))
    }

    pub fn require_rate_limiting_policy(&mut self, policy_name: impl Into<String>) -> &mut Self {
        self.with_typed_metadata(RateLimitEndpointMetadata::Enabled(Some(policy_name.into())))
    }

    pub fn require_antiforgery(&mut self) -> &mut Self {
        self.with_typed_metadata(AntiforgeryEndpointMetadata::Required)
    }

    pub fn ignore_antiforgery(&mut self) -> &mut Self {
        self.with_typed_metadata(AntiforgeryEndpointMetadata::Disabled)
    }

    pub fn disable_rate_limiting(&mut self) -> &mut Self {
        self.with_typed_metadata(RateLimitEndpointMetadata::Disabled)
    }

    pub fn register_startup_check<K: 'static, F>(&mut self, check: F) -> &mut Self
    where
        F: Fn(&WebApplication) -> WebResult<()> + Send + Sync + 'static,
    {
        self.app.register_startup_check::<K, F>(check);
        self
    }
}

pub(crate) fn push_unique_tag(tags: &mut Vec<String>, tag: impl Into<String>) {
    let tag = tag.into();

    if !tags.iter().any(|existing| existing == &tag) {
        tags.push(tag);
    }
}

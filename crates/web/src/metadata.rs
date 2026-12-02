use http::StatusCode;

use crate::app::WebApplication;
use crate::error::{WebError, WebResult};
use crate::router::RouteId;

#[derive(Clone, Debug, Default)]
pub struct RouteMetadata {
    pub(crate) name: Option<String>,
    pub(crate) summary: Option<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) produces: Vec<ProducesMetadata>,
}

impl RouteMetadata {
    pub(crate) fn add_tag(&mut self, tag: impl Into<String>) {
        push_unique_tag(&mut self.tags, tag);
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    pub fn produces(&self) -> &[ProducesMetadata] {
        &self.produces
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducesMetadata {
    pub(crate) status: StatusCode,
    pub(crate) content_type: Option<String>,
}

impl ProducesMetadata {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }
}

pub struct RouteHandlerBuilder<'a> {
    app: &'a mut WebApplication,
    id: RouteId,
}

impl<'a> RouteHandlerBuilder<'a> {
    pub(crate) fn new(app: &'a mut WebApplication, id: RouteId) -> Self {
        Self { app, id }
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
        self.app.metadata_mut(&self.id).summary = Some(summary.into());
        self
    }

    pub fn with_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        self.app.metadata_mut(&self.id).add_tag(tag);
        self
    }

    pub fn with_tags<I, S>(&mut self, tags: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for tag in tags {
            self.app.metadata_mut(&self.id).add_tag(tag);
        }

        self
    }

    pub fn produces(&mut self, status: StatusCode) -> &mut Self {
        self.app
            .metadata_mut(&self.id)
            .produces
            .push(ProducesMetadata {
                status,
                content_type: None,
            });
        self
    }

    pub fn produces_with_content_type(
        &mut self,
        status: StatusCode,
        content_type: impl Into<String>,
    ) -> &mut Self {
        self.app
            .metadata_mut(&self.id)
            .produces
            .push(ProducesMetadata {
                status,
                content_type: Some(content_type.into()),
            });
        self
    }
}

pub(crate) fn push_unique_tag(tags: &mut Vec<String>, tag: impl Into<String>) {
    let tag = tag.into();

    if !tags.iter().any(|existing| existing == &tag) {
        tags.push(tag);
    }
}

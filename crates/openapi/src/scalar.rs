use std::collections::BTreeMap;

use http::StatusCode;
use rustnx_web::{Results, RouteHandlerBuilder, WebApplication, WebResult};
use serde_json::Value;

use crate::ext::DEFAULT_OPENAPI_PATH;
use crate::generator::EXCLUDE_METADATA_KEY;

/// Default route path used by [`ScalarWebApplicationExt::map_scalar_api_reference`].
pub const DEFAULT_SCALAR_PATH: &str = "/scalar/v1";

/// Default CDN bundle URL for `@scalar/api-reference`.
pub const DEFAULT_SCALAR_CDN_URL: &str = "https://cdn.jsdelivr.net/npm/@scalar/api-reference";

/// Configuration options for serving the Scalar API Reference UI.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScalarOptions {
    pub openapi_url: String,
    pub title: String,
    pub theme: String,
    pub custom_css: Option<String>,
    pub cdn_url: String,
    pub configuration: BTreeMap<String, Value>,
}

impl Default for ScalarOptions {
    fn default() -> Self {
        Self {
            openapi_url: DEFAULT_OPENAPI_PATH.to_string(),
            title: "RustNX API Reference".to_string(),
            theme: "default".to_string(),
            custom_css: None,
            cdn_url: DEFAULT_SCALAR_CDN_URL.to_string(),
            configuration: BTreeMap::new(),
        }
    }
}

/// Builder methods take `&mut self` so they chain inside
/// [`ScalarWebApplicationExt::map_scalar_with`]:
///
/// ```no_run
/// # use rustnx_openapi::ScalarWebApplicationExt;
/// # let mut app = rustnx_web::WebApplication::builder().build();
/// app.map_scalar_with("/docs", |options| {
///     options.with_title("Catalog API").with_theme("moon");
/// })?;
/// # Ok::<(), rustnx_web::WebError>(())
/// ```
impl ScalarOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_openapi_url(&mut self, url: impl Into<String>) -> &mut Self {
        self.openapi_url = url.into();
        self
    }

    pub fn with_title(&mut self, title: impl Into<String>) -> &mut Self {
        self.title = title.into();
        self
    }

    pub fn with_theme(&mut self, theme: impl Into<String>) -> &mut Self {
        self.theme = theme.into();
        self
    }

    pub fn with_custom_css(&mut self, css: impl Into<String>) -> &mut Self {
        self.custom_css = Some(css.into());
        self
    }

    pub fn with_cdn_url(&mut self, url: impl Into<String>) -> &mut Self {
        self.cdn_url = url.into();
        self
    }

    pub fn with_configuration(
        &mut self,
        key: impl Into<String>,
        value: impl Into<Value>,
    ) -> &mut Self {
        self.configuration.insert(key.into(), value.into());
        self
    }
}

/// Renders the standalone HTML5 page embedding the Scalar API Reference UI.
pub fn render_scalar_page(options: &ScalarOptions) -> String {
    let title = escape_html(&options.title);
    let openapi_url = escape_html(&options.openapi_url);
    let cdn_url = escape_html(&options.cdn_url);
    let custom_css = options
        .custom_css
        .as_deref()
        .map(sanitize_style_block)
        .unwrap_or_default();

    let mut config_map = serde_json::Map::new();
    config_map.insert("theme".to_string(), Value::String(options.theme.clone()));
    for (key, value) in &options.configuration {
        config_map.insert(key.clone(), value.clone());
    }
    let config_json = escape_html(&Value::Object(config_map).to_string());

    format!(
        r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>{title}</title>
    <style>
      body {{
        margin: 0;
        padding: 0;
      }}
      {custom_css}
    </style>
  </head>
  <body>
    <script
      id="api-reference"
      data-url="{openapi_url}"
      data-configuration='{config_json}'
    ></script>
    <script src="{cdn_url}"></script>
  </body>
</html>
"#
    )
}

/// Extension methods on [`WebApplication`] for mounting the Scalar API Reference UI.
pub trait ScalarWebApplicationExt {
    fn map_scalar(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>>;

    /// Mounts the Scalar UI at `path`, configuring [`ScalarOptions`] on top of the defaults.
    fn map_scalar_with(
        &mut self,
        path: &str,
        configure: impl FnOnce(&mut ScalarOptions),
    ) -> WebResult<RouteHandlerBuilder<'_>>;

    fn map_scalar_api_reference(&mut self) -> WebResult<RouteHandlerBuilder<'_>>;
}

impl ScalarWebApplicationExt for WebApplication {
    fn map_scalar(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>> {
        register_scalar_route(self, path, ScalarOptions::default())
    }

    fn map_scalar_with(
        &mut self,
        path: &str,
        configure: impl FnOnce(&mut ScalarOptions),
    ) -> WebResult<RouteHandlerBuilder<'_>> {
        let mut options = ScalarOptions::default();
        configure(&mut options);
        register_scalar_route(self, path, options)
    }

    fn map_scalar_api_reference(&mut self) -> WebResult<RouteHandlerBuilder<'_>> {
        register_scalar_route(self, DEFAULT_SCALAR_PATH, ScalarOptions::default())
    }
}

fn register_scalar_route<'a>(
    app: &'a mut WebApplication,
    path: &str,
    options: ScalarOptions,
) -> WebResult<RouteHandlerBuilder<'a>> {
    let html = render_scalar_page(&options);
    let mut builder = app.map_get(path, move || {
        let html = html.clone();
        async move { Results::html(StatusCode::OK, html) }
    })?;
    builder.with_metadata(EXCLUDE_METADATA_KEY, true);
    Ok(builder)
}

fn escape_html(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn sanitize_style_block(raw: &str) -> String {
    let mut out = raw.to_string();
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(pos) = lower.find("</style") else {
            break;
        };
        out.replace_range(pos..pos + 2, "<\\/ ");
    }
    out
}

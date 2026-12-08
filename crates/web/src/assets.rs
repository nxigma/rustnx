use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderValue, StatusCode, header};

use crate::context::RequestContext;
use crate::error::{WebError, WebResult};
use crate::response::{Results, WebResponse};
use crate::router::BoxFuture;
use crate::static_files;

const INDEX_FILE: &str = "index.html";
const NOT_FOUND: &str = "asset not found";

/// A single in-memory or embedded asset.
#[derive(Clone)]
pub struct Asset {
    data: Cow<'static, [u8]>,
    content_type: Option<&'static str>,
    cache_control: Option<&'static str>,
}

impl Asset {
    pub fn from_static(data: &'static [u8]) -> Self {
        Self::from_cow(Cow::Borrowed(data))
    }

    pub fn from_vec(data: Vec<u8>) -> Self {
        Self::from_cow(Cow::Owned(data))
    }

    pub fn from_cow(data: Cow<'static, [u8]>) -> Self {
        Self {
            data,
            content_type: None,
            cache_control: None,
        }
    }

    /// Overrides the content type inferred from the asset path.
    pub fn with_content_type(mut self, content_type: &'static str) -> Self {
        self.content_type = Some(content_type);
        self
    }

    /// Sets the `Cache-Control` header for this asset.
    pub fn with_cache_control(mut self, cache_control: &'static str) -> Self {
        self.cache_control = Some(cache_control);
        self
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn content_type(&self) -> Option<&'static str> {
        self.content_type
    }

    pub fn cache_control(&self) -> Option<&'static str> {
        self.cache_control
    }

    fn into_bytes(self) -> Bytes {
        match self.data {
            Cow::Borrowed(data) => Bytes::from_static(data),
            Cow::Owned(data) => Bytes::from(data),
        }
    }
}

impl From<&'static [u8]> for Asset {
    fn from(data: &'static [u8]) -> Self {
        Self::from_static(data)
    }
}

impl From<Vec<u8>> for Asset {
    fn from(data: Vec<u8>) -> Self {
        Self::from_vec(data)
    }
}

/// Supplies assets by relative path.
///
/// Paths use `/` separators with no leading slash. Returning `None` means the
/// asset does not exist. The core trait has no external dependencies; adapter
/// implementations for `rust-embed` and `include_dir` are feature-gated.
pub trait AssetProvider: Send + Sync + 'static {
    fn get(&self, path: &str) -> Option<Asset>;
}

#[cfg(feature = "rust-embed")]
impl<T> AssetProvider for T
where
    T: rust_embed::RustEmbed + Send + Sync + 'static,
{
    fn get(&self, path: &str) -> Option<Asset> {
        let file = <T as rust_embed::RustEmbed>::get(path)?;
        Some(Asset::from_cow(file.data))
    }
}

#[cfg(feature = "include-dir")]
pub struct IncludeDirAssets(pub &'static include_dir::Dir<'static>);

#[cfg(feature = "include-dir")]
impl IncludeDirAssets {
    pub const fn new(dir: &'static include_dir::Dir<'static>) -> Self {
        Self(dir)
    }
}

#[cfg(feature = "include-dir")]
impl AssetProvider for IncludeDirAssets {
    fn get(&self, path: &str) -> Option<Asset> {
        let file = self.0.get_file(path)?;
        Some(Asset::from_vec(file.contents().to_vec()))
    }
}

pub(crate) fn handler(
    provider: Arc<dyn AssetProvider>,
    wildcard: bool,
) -> impl Fn(RequestContext) -> BoxFuture + Send + Sync + 'static {
    move |context| {
        let provider = Arc::clone(&provider);

        Box::pin(async move {
            let request_path = if wildcard {
                context.param("path").unwrap_or("")
            } else {
                ""
            };

            serve(provider.as_ref(), request_path)
        })
    }
}

pub(crate) fn fallback_handler(
    asset: Asset,
    path: String,
) -> impl Fn(RequestContext) -> BoxFuture + Send + Sync + 'static {
    move |_context| {
        let asset = asset.clone();
        let path = path.clone();

        Box::pin(async move { respond(&path, asset) })
    }
}

pub(crate) fn resolve_fallback(
    provider: &dyn AssetProvider,
    file: &str,
) -> WebResult<(String, Asset)> {
    let path = normalize_asset_path(file)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| WebError::Internal(format!("fallback asset path {file:?} is not valid")))?;
    let asset = provider
        .get(&path)
        .ok_or_else(|| WebError::Internal(format!("fallback asset {file:?} was not found")))?;

    Ok((path, asset))
}

pub(crate) fn root_route(prefix: &str) -> String {
    if prefix.is_empty() {
        "/".to_string()
    } else {
        prefix.to_string()
    }
}

fn serve(provider: &dyn AssetProvider, request_path: &str) -> WebResult<WebResponse> {
    let Some(path) = normalize_asset_path(request_path) else {
        return Err(not_found());
    };

    for key in asset_keys(&path) {
        if let Some(asset) = provider.get(&key) {
            return respond(&key, asset);
        }
    }

    Err(not_found())
}

fn asset_keys(path: &str) -> Vec<String> {
    if path.is_empty() {
        return vec![INDEX_FILE.to_string()];
    }

    vec![path.to_string(), format!("{path}/{INDEX_FILE}")]
}

fn normalize_asset_path(request_path: &str) -> Option<String> {
    let request_path = request_path.trim_start_matches('/');
    if request_path.contains('\\') || request_path.contains('\0') {
        return None;
    }

    let mut segments = Vec::new();
    for segment in request_path.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            segment => segments.push(segment),
        }
    }

    Some(segments.join("/"))
}

fn respond(path: &str, asset: Asset) -> WebResult<WebResponse> {
    let content_type = asset
        .content_type
        .unwrap_or_else(|| static_files::content_type(Path::new(path)));
    let cache_control = asset.cache_control;
    let content_length = HeaderValue::from_str(&asset.data().len().to_string())
        .map_err(|error| WebError::Internal(error.to_string()))?;
    let mut response = Results::bytes(StatusCode::OK, asset.into_bytes(), content_type)?;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, content_length);
    if let Some(cache_control) = cache_control {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_str(cache_control)
                .map_err(|error| WebError::Internal(error.to_string()))?,
        );
    }

    Ok(response)
}

fn not_found() -> WebError {
    WebError::NotFound(NOT_FOUND.to_string())
}

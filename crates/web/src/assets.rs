use std::borrow::Cow;
#[cfg(feature = "include-dir")]
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "include-dir")]
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use sha2::{Digest, Sha256};

use crate::caching::{self, Validators};
use crate::context::RequestContext;
use crate::error::{WebError, WebResult};
use crate::response::{Results, WebResponse};
use crate::router::BoxFuture;
use crate::static_files;

const INDEX_FILE: &str = "index.html";
const NOT_FOUND: &str = "asset not found";

/// Number of lowercase hex characters in an asset content fingerprint.
pub const ASSET_FINGERPRINT_LEN: usize = 16;

/// `Cache-Control` sent for fingerprinted asset URLs.
pub const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// `Cache-Control` sent for assets without an explicit policy: caches may
/// store the response but must revalidate it with the `ETag`.
pub const DEFAULT_ASSET_CACHE_CONTROL: &str = "no-cache";

/// A single in-memory or embedded asset.
#[derive(Clone)]
pub struct Asset {
    data: Cow<'static, [u8]>,
    content_type: Option<&'static str>,
    cache_control: Option<&'static str>,
    sha256: Option<[u8; 32]>,
    last_modified: Option<SystemTime>,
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
            sha256: None,
            last_modified: None,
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

    /// Supplies a precomputed SHA-256 digest of the asset contents.
    ///
    /// Build-time digests (such as `rust-embed` metadata) avoid hashing the
    /// asset on every request. The digest must match the data.
    pub fn with_sha256(mut self, digest: [u8; 32]) -> Self {
        self.sha256 = Some(digest);
        self
    }

    /// Sets the modification time sent as `Last-Modified`.
    pub fn with_last_modified(mut self, last_modified: SystemTime) -> Self {
        self.last_modified = Some(last_modified);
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

    pub fn last_modified(&self) -> Option<SystemTime> {
        self.last_modified
    }

    /// SHA-256 digest of the contents, computed when no precomputed digest
    /// was supplied.
    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
            .unwrap_or_else(|| Sha256::digest(self.data.as_ref()).into())
    }

    /// Strong entity tag derived from the content digest.
    pub fn etag(&self) -> String {
        format!("\"{}\"", caching::hex(&self.sha256()[..16]))
    }

    /// Content fingerprint: the first [`ASSET_FINGERPRINT_LEN`] hex
    /// characters of the SHA-256 digest.
    pub fn fingerprint(&self) -> String {
        caching::hex(&self.sha256()[..ASSET_FINGERPRINT_LEN / 2])
    }

    /// Returns `path` with the content fingerprint inserted before the file
    /// extension (`js/app.js` becomes `js/app.<fingerprint>.js`).
    ///
    /// Requests for the fingerprinted path are served from the original asset
    /// with [`IMMUTABLE_CACHE_CONTROL`] when the fingerprint still matches.
    pub fn fingerprinted_path(&self, path: &str) -> String {
        let fingerprint = self.fingerprint();
        let name_start = path.rfind('/').map_or(0, |index| index + 1);
        match path[name_start..].rfind('.') {
            Some(dot) if dot > 0 => {
                let dot = name_start + dot;
                format!("{}.{fingerprint}{}", &path[..dot], &path[dot..])
            }
            _ => format!("{path}.{fingerprint}"),
        }
    }

    fn with_digest(mut self) -> Self {
        if self.sha256.is_none() {
            self.sha256 = Some(self.sha256());
        }
        self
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
        let mut asset = Asset::from_cow(file.data).with_sha256(file.metadata.sha256_hash());
        if let Some(secs) = file.metadata.last_modified() {
            asset = asset
                .with_last_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs));
        }
        Some(asset)
    }
}

#[cfg(feature = "include-dir")]
pub struct IncludeDirAssets {
    dir: &'static include_dir::Dir<'static>,
    digests: OnceLock<Mutex<HashMap<String, [u8; 32]>>>,
}

#[cfg(feature = "include-dir")]
impl IncludeDirAssets {
    pub const fn new(dir: &'static include_dir::Dir<'static>) -> Self {
        Self {
            dir,
            digests: OnceLock::new(),
        }
    }

    pub fn dir(&self) -> &'static include_dir::Dir<'static> {
        self.dir
    }

    fn digest(&self, path: &str, contents: &[u8]) -> [u8; 32] {
        let cache = self.digests.get_or_init(|| Mutex::new(HashMap::new()));
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(digest) = cache.get(path) {
            return *digest;
        }
        let digest: [u8; 32] = Sha256::digest(contents).into();
        cache.insert(path.to_string(), digest);
        digest
    }
}

#[cfg(feature = "include-dir")]
impl AssetProvider for IncludeDirAssets {
    fn get(&self, path: &str) -> Option<Asset> {
        let file = self.dir.get_file(path)?;
        let contents = file.contents();
        let digest = self.digest(path, contents);
        Some(Asset::from_static(contents).with_sha256(digest))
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

            serve(
                provider.as_ref(),
                request_path,
                context.method(),
                context.headers(),
            )
        })
    }
}

pub(crate) fn fallback_handler(
    asset: Asset,
    path: String,
) -> impl Fn(RequestContext) -> BoxFuture + Send + Sync + 'static {
    // The fallback asset is fixed, so hash it once instead of per request.
    let asset = asset.with_digest();
    move |context| {
        let asset = asset.clone();
        let path = path.clone();

        Box::pin(async move {
            respond(
                &path,
                asset,
                Freshness::Revalidate,
                context.method(),
                context.headers(),
            )
        })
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Freshness {
    /// Served from its canonical path; revalidated through the `ETag`.
    Revalidate,
    /// Served from a fingerprinted path whose contents never change.
    Immutable,
}

fn serve(
    provider: &dyn AssetProvider,
    request_path: &str,
    method: &Method,
    headers: &HeaderMap,
) -> WebResult<WebResponse> {
    let Some(path) = normalize_asset_path(request_path) else {
        return Err(not_found());
    };

    for key in asset_keys(&path) {
        if let Some(asset) = provider.get(&key) {
            return respond(
                &key,
                asset.with_digest(),
                Freshness::Revalidate,
                method,
                headers,
            );
        }
    }

    if let Some((key, fingerprint)) = split_fingerprint(&path)
        && let Some(asset) = provider.get(&key)
    {
        let asset = asset.with_digest();
        if asset.fingerprint() == fingerprint {
            return respond(&key, asset, Freshness::Immutable, method, headers);
        }
    }

    Err(not_found())
}

/// Splits `dir/name.<fingerprint>.ext` into (`dir/name.ext`, fingerprint).
fn split_fingerprint(path: &str) -> Option<(String, &str)> {
    let name_start = path.rfind('/').map_or(0, |index| index + 1);
    let name = &path[name_start..];
    let dot = name.rfind('.')?;
    let last = &name[dot + 1..];
    let (base, fingerprint, extension) = if is_fingerprint(last) {
        (&name[..dot], last, "")
    } else {
        let stem = &name[..dot];
        let inner = stem.rfind('.')?;
        (&stem[..inner], &stem[inner + 1..], &name[dot..])
    };
    if base.is_empty() || !is_fingerprint(fingerprint) {
        return None;
    }

    Some((
        format!("{}{base}{extension}", &path[..name_start]),
        fingerprint,
    ))
}

fn is_fingerprint(value: &str) -> bool {
    value.len() == ASSET_FINGERPRINT_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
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

fn respond(
    path: &str,
    asset: Asset,
    freshness: Freshness,
    method: &Method,
    request_headers: &HeaderMap,
) -> WebResult<WebResponse> {
    let etag = asset.etag();
    let cache_control = asset.cache_control.unwrap_or(match freshness {
        Freshness::Immutable => IMMUTABLE_CACHE_CONTROL,
        Freshness::Revalidate => DEFAULT_ASSET_CACHE_CONTROL,
    });
    let validators = Validators {
        etag: Some(&etag),
        last_modified: asset.last_modified,
        cache_control: Some(cache_control),
    };
    if validators.is_not_modified(method, request_headers) {
        return validators.not_modified();
    }

    let content_type = asset
        .content_type
        .unwrap_or_else(|| static_files::content_type(Path::new(path)));
    let content_length = HeaderValue::from_str(&asset.data().len().to_string())
        .map_err(|error| WebError::Internal(error.to_string()))?;
    let mut response = Results::bytes(StatusCode::OK, asset.into_bytes(), content_type)?;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, content_length);
    validators.apply(headers)?;

    Ok(response)
}

fn not_found() -> WebError {
    WebError::NotFound(NOT_FOUND.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprinted_paths_round_trip() {
        let asset = Asset::from_static(b"body {}");
        let fingerprint = asset.fingerprint();
        assert_eq!(fingerprint.len(), ASSET_FINGERPRINT_LEN);

        for path in [
            "app.js",
            "css/site.min.css",
            "LICENSE",
            "dir.v1/readme",
            ".env",
        ] {
            let fingerprinted = asset.fingerprinted_path(path);
            assert_eq!(
                split_fingerprint(&fingerprinted),
                Some((path.to_string(), fingerprint.as_str())),
                "path: {path}"
            );
        }
        assert_eq!(
            asset.fingerprinted_path("css/site.css"),
            format!("css/site.{fingerprint}.css")
        );
    }

    #[test]
    fn rejects_non_fingerprint_names() {
        assert_eq!(split_fingerprint("app.js"), None);
        assert_eq!(split_fingerprint("app.0123456789abcdeg.js"), None);
        assert_eq!(split_fingerprint("app.0123456789ABCDEF.js"), None);
        assert_eq!(split_fingerprint(".0123456789abcdef.js"), None);
        assert_eq!(split_fingerprint("0123456789abcdef.js"), None);
    }
}

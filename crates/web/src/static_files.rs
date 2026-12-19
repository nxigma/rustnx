use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use tokio::fs::File;
use tokio_util::io::ReaderStream;

use crate::caching::{self, Validators};
use crate::context::RequestContext;
use crate::error::{WebError, WebResult};
use crate::response::{Results, WebResponse};
use crate::router::BoxFuture;

const INDEX_FILE: &str = "index.html";
const NOT_FOUND: &str = "static file not found";

pub(crate) fn canonical_root(root: impl AsRef<Path>) -> WebResult<Arc<PathBuf>> {
    let root = root.as_ref();
    let canonical = std::fs::canonicalize(root).map_err(|error| {
        WebError::Internal(format!(
            "static root {} is not accessible: {error}",
            root.display()
        ))
    })?;

    if !canonical.is_dir() {
        return Err(WebError::Internal(format!(
            "static root {} is not a directory",
            canonical.display()
        )));
    }

    Ok(Arc::new(canonical))
}

pub(crate) fn route_patterns(request_path: &str) -> (Vec<String>, String) {
    let base = crate::group::normalize_prefix(request_path);
    let exact = if base.is_empty() {
        vec!["/".to_string()]
    } else {
        vec![base.clone(), format!("{base}/")]
    };
    let wildcard = if base.is_empty() {
        "/{*path}".to_string()
    } else {
        format!("{base}/{{*path}}")
    };

    (exact, wildcard)
}

pub(crate) fn handler(
    root: Arc<PathBuf>,
    wildcard: bool,
) -> impl Fn(RequestContext) -> BoxFuture + Send + Sync + 'static {
    move |context| {
        let root = Arc::clone(&root);

        Box::pin(async move {
            let request_path = if wildcard {
                context.param("path").unwrap_or("")
            } else {
                ""
            };

            serve(&root, request_path, context.method(), context.headers()).await
        })
    }
}

async fn serve(
    root: &Path,
    request_path: &str,
    method: &Method,
    request_headers: &HeaderMap,
) -> WebResult<WebResponse> {
    let relative = sanitize(request_path)?;
    let candidate = root.join(relative);
    let path = resolve_file(root, &candidate).await?;

    let file = File::open(&path).await.map_err(map_io_error)?;
    let metadata = file.metadata().await.map_err(map_io_error)?;
    if !metadata.is_file() {
        return Err(not_found());
    }

    let last_modified = metadata.modified().ok();
    let etag = file_etag(metadata.len(), last_modified);
    let validators = Validators {
        etag: Some(&etag),
        last_modified,
        cache_control: None,
    };
    if validators.is_not_modified(method, request_headers) {
        return validators.not_modified();
    }

    let mut headers = HeaderMap::new();
    validators.apply(&mut headers)?;
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&metadata.len().to_string())
            .map_err(|error| WebError::Internal(error.to_string()))?,
    );

    Results::stream_with_headers(
        ReaderStream::new(file),
        StatusCode::OK,
        content_type(&path),
        headers,
    )
}

async fn resolve_file(root: &Path, candidate: &Path) -> WebResult<PathBuf> {
    let canonical = tokio::fs::canonicalize(candidate)
        .await
        .map_err(map_io_error)?;

    if !canonical.starts_with(root) {
        return Err(not_found());
    }

    let metadata = tokio::fs::metadata(&canonical)
        .await
        .map_err(map_io_error)?;
    if metadata.is_file() {
        return Ok(canonical);
    }
    if !metadata.is_dir() {
        return Err(not_found());
    }

    let index = canonical.join(INDEX_FILE);
    let index = tokio::fs::canonicalize(&index)
        .await
        .map_err(map_io_error)?;

    if !index.starts_with(root) {
        return Err(not_found());
    }

    let metadata = tokio::fs::metadata(&index).await.map_err(map_io_error)?;
    if metadata.is_file() {
        Ok(index)
    } else {
        Err(not_found())
    }
}

fn sanitize(request_path: &str) -> WebResult<PathBuf> {
    let request_path = request_path.trim_start_matches('/');
    if request_path.is_empty() {
        return Ok(PathBuf::new());
    }

    if request_path.contains('\\') || request_path.contains('\0') {
        return Err(not_found());
    }

    let mut relative = PathBuf::new();
    for component in Path::new(request_path).components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(not_found());
            }
        }
    }

    Ok(relative)
}

/// Weak validator from file size and modification time; the contents are not
/// hashed so serving large files stays streaming-only.
fn file_etag(len: u64, modified: Option<std::time::SystemTime>) -> String {
    let nanos = modified
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    let mut bytes = [0u8; 24];
    bytes[..8].copy_from_slice(&len.to_be_bytes());
    bytes[8..].copy_from_slice(&nanos.to_be_bytes());
    format!("W/\"{}\"", caching::hex(&bytes))
}

fn not_found() -> WebError {
    WebError::NotFound(NOT_FOUND.to_string())
}

fn map_io_error(error: std::io::Error) -> WebError {
    match error.kind() {
        std::io::ErrorKind::NotFound
        | std::io::ErrorKind::NotADirectory
        | std::io::ErrorKind::PermissionDenied => not_found(),
        _ => WebError::Io(error),
    }
}

pub(crate) fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogg" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

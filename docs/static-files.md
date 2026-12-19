# Static Files and Embedded Assets

`rustnx-web` can serve files from a directory on disk or from an in-memory
`AssetProvider`. Both APIs are available on `WebApplication` and `RouteGroup`;
group prefixes apply normally.

## Filesystem Static Files

`map_static` serves a canonicalized directory under a URL prefix:

```rust
use rustnx::web::WebApplication;

let mut app = WebApplication::builder().build();
app.map_static("/assets", "./public")?;
```

Use `GET /assets/app.js` for files and `GET /assets/` (or `GET /assets`) for the
directory index.

- The root is canonicalized at registration time; a missing path or a
  non-directory is a registration error.
- File requests are streamed with `Content-Length` and a `Content-Type` inferred
  from the file extension. Unknown extensions use `application/octet-stream`.
- Directory requests resolve to `index.html` inside that directory.
- `HEAD` works through the normal `GET` fallback and returns headers without a
  body.
- Requests containing `..`, backslashes, absolute paths, or symlinks that
  resolve outside the root return `404 Not Found`.
- `GET`/`HEAD` responses carry a weak `ETag` derived from the file size and
  modification time (nanoseconds) plus `Last-Modified`. Matching `If-None-Match`
  or `If-Modified-Since` requests return `304 Not Modified` without opening the
  body stream. No default `Cache-Control` is added, and `map_static` does not
  serve content-fingerprinted URLs; use an `AssetProvider` when you need
  immutable fingerprinting.

Group prefixes apply normally:

```rust
let mut api = app.group("/api");
api.map_static("/assets", "./public")?;
// GET /api/assets/app.js
```

## In-Memory and Embedded Assets

The dependency-free core is `AssetProvider`:

```rust
use rustnx::web::{Asset, AssetProvider, WebApplication};

struct Assets;

impl AssetProvider for Assets {
    fn get(&self, path: &str) -> Option<Asset> {
        match path {
            "index.html" => Some(Asset::from_static(include_bytes!("../public/index.html"))),
            "app.js" => Some(Asset::from_static(include_bytes!("../public/app.js"))),
            _ => None,
        }
    }
}

let mut app = WebApplication::builder().build();
app.map_assets("/assets", Assets)?;
```

Asset keys are relative to the provider root and do not start with `/`.
`map_assets` registers both the exact prefix and a wildcard route, so directory
requests resolve to `index.html` just like `map_static`.

Use `Asset::from_vec(...)` for owned bytes, `Asset::from_cow(...)` for borrowed
or owned bytes, `.with_content_type("application/wasm")` to override
extension-based detection, and `.with_cache_control("public, max-age=3600")`
to set a cache policy for that asset.

### Caching, ETags, and fingerprints

- Asset responses carry a strong `ETag` derived from the SHA-256 content digest
  and default to `Cache-Control: no-cache`, so caches may store the response but
  must revalidate it with `If-None-Match`. `If-Modified-Since` is evaluated when
  the asset has a `Last-Modified` value (`.with_last_modified(...)`).
- Conditional `GET`/`HEAD` requests that match return `304 Not Modified` with
  the validators and no body or `Content-Type`. `If-None-Match` takes precedence
  over `If-Modified-Since`, and entity-tag comparison is weak.
- A `.with_cache_control(...)` policy overrides the default for that asset,
  including on fingerprinted URLs.
- `Asset::fingerprint()` returns the first 16 hex characters of the SHA-256
  digest, and `Asset::fingerprinted_path("js/app.js")` inserts it before the
  extension (`js/app.<fingerprint>.js`). Requests for a matching fingerprinted
  path are served with `Cache-Control: public, max-age=31536000, immutable`
  (`IMMUTABLE_CACHE_CONTROL`) unless the asset sets its own policy. A stale or
  unknown fingerprint returns `404 Not Found`; canonical URLs keep using the
  normal revalidation policy.
- Precomputed digests avoid hashing on each request: `.with_sha256(digest)`
  supplies a SHA-256 digest (it must match the data) and `.with_last_modified`
  supplies the `Last-Modified` time. Custom providers should return assets with
  these set where possible.

### `rust-embed`

Enable the facade feature and add the `rust-embed` derive crate:

```toml
[dependencies]
rust-embed = "8"
rustnx = { version = "0.10", features = ["web", "rust-embed"] }
```

```rust
use rustnx::web::WebApplication;

#[derive(rust_embed::RustEmbed)]
#[folder = "public"]
struct Assets;

let mut app = WebApplication::builder().build();
app.map_assets("/assets", Assets)?;
```

### `include_dir`

Enable the facade feature and add `include_dir`:

```toml
[dependencies]
include_dir = "0.7"
rustnx = { version = "0.10", features = ["web", "include-dir"] }
```

```rust
use include_dir::{Dir, include_dir};
use rustnx::web::WebApplication;
use rustnx::web::assets::IncludeDirAssets;

static ASSETS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/public");

let mut app = WebApplication::builder().build();
app.map_assets("/assets", IncludeDirAssets::new(&ASSETS))?;
```

The `include_dir` adapter borrows the embedded static bytes (no per-response
copy) and caches each file's SHA-256 digest on first use, so ETags and
fingerprinted URLs work with no repeated hashing.

## SPA Fallback

`map_fallback_to_file` serves one asset for requests that do not match another
route:

```rust
app.map_assets("/assets", Assets)?;
app.map_fallback_to_file("index.html", Assets)?;
```

- Register the fallback after API and asset routes.
- The fallback file is resolved at registration time; a missing asset is a
  registration error.
- An exact `GET` route at the group root is preserved. For example, if `/` is
  already registered, the fallback only covers other paths.
- The fallback asset carries the same `ETag` / `Last-Modified` validators and
  conditional request handling as other assets; its digest is computed once at
  registration.
- Do not combine `map_fallback_to_file` with `map_assets("/", ...)`: both claim
  the root and wildcard routes.

```rust
let mut app_group = app.group("/app");
app_group.map_fallback_to_file("index.html", Assets)?;
// GET /app and GET /app/dashboard -> index.html
```

## Limitations

- Neither helper implements range requests or precompressed (Brotli/Gzip)
  variants yet.
- `map_static` uses a weak ETag based on size and modification time rather than
  hashing file contents, because files are streamed. It also has no
  content-fingerprinted URL form; only `AssetProvider` assets support
  fingerprinted paths and immutable caching.
- The `rust-embed` adapter takes its digest and modification time from
  build-time metadata. The `include_dir` adapter has no modification time and
  computes each digest on first request. Large dynamically generated assets
  should be returned with `.with_sha256(...)` to avoid hashing per request.
- Keep static roots limited to files that are safe to expose publicly.

Remaining work in the [roadmap](../README.md#roadmap) covers a build-time asset
manifest with direct route registration, Brotli/Gzip precompression, and an
optional built-in embedding macro.

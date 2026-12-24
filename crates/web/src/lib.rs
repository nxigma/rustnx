#![doc = include_str!("../README.md")]

pub mod antiforgery;
pub mod app;
pub mod assets;
mod caching;
pub mod context;
pub mod cookie;
pub mod cors;
pub mod data_protection;
pub mod endpoint;
pub mod error;
pub mod extract;
pub mod filter;
pub mod forwarded;
pub mod group;
pub mod logging;
pub mod metadata;
pub mod middleware;
pub mod problem;
pub mod rate_limit;
pub mod response;
pub mod router;
pub mod sse;
mod static_files;

pub use antiforgery::{
    Antiforgery, AntiforgeryEndpointMetadata, AntiforgeryFilter, AntiforgeryOptions,
    AntiforgeryServiceCollectionExt, AntiforgeryTokenFormat, AntiforgeryTokenOptions,
    AntiforgeryTokenSet, DEFAULT_ANTIFORGERY_COOKIE_NAME, DEFAULT_ANTIFORGERY_FORM_FIELD_NAME,
    DEFAULT_ANTIFORGERY_HEADER_NAME, MIN_ANTIFORGERY_KEY_BYTES, SessionTokenResolver,
    endpoint_antiforgery_requirement,
};
pub use app::{
    DEFAULT_BODY_READ_TIMEOUT, DEFAULT_HEADER_READ_TIMEOUT, DEFAULT_MAX_BODY_SIZE_BYTES,
    DEFAULT_MAX_CONNECTIONS, HttpServerOptions, WebApplication, WebApplicationBuilder, WebServer,
};
pub use assets::{
    ASSET_FINGERPRINT_LEN, Asset, AssetProvider, DEFAULT_ASSET_CACHE_CONTROL,
    IMMUTABLE_CACHE_CONTROL,
};
pub use context::{HttpContext, RequestContext};
pub use cookie::{
    CookieOptions, SameSite, append_set_cookie, format_set_cookie, parse_cookie_values,
};
pub use cors::{CorsOptions, CorsPolicy, CorsPolicyBuilder, InvalidCorsPolicy};
pub use data_protection::{
    DATA_PROTECTION_PAYLOAD_OVERHEAD, DEFAULT_DATA_PROTECTION_APPLICATION_NAME,
    DEFAULT_KEY_LIFETIME, DEFAULT_KEY_ROTATION_LEAD, DataProtectionAlgorithm, DataProtectionClock,
    DataProtectionError, DataProtectionKey, DataProtectionOptions, DataProtectionProvider,
    DataProtectionServiceCollectionExt, DataProtector, FileSystemKeyStore, InMemoryKeyStore,
    KeyStore, MIN_KEY_LIFETIME,
};
pub use endpoint::Endpoint;
pub use error::{
    BindingIssue, BindingSource, CustomError, REQUEST_BINDING_PROBLEM_TITLE,
    REQUEST_BINDING_PROBLEM_TYPE, TIMEOUT_PROBLEM_TYPE, VALIDATION_PROBLEM_TYPE, WebError,
    WebResult,
};
pub use extract::{
    EndpointHandler, FromBody, FromHeader, FromQuery, FromRequest, FromRoute, FromServices,
    FromServicesArc, JSON_CONTENT_TYPE,
};
pub use filter::{EndpointFilter, EndpointFilterContext, FilterFuture, FilterNext};
pub use forwarded::{ForwardedHeaders, ForwardedHeadersOptions, is_ip_in_cidr, is_proxy_trusted};
pub use group::RouteGroup;
pub use logging::{HttpLoggingOptions, http_logging_middleware};
pub use metadata::{
    AcceptsMetadata, MetadataValue, PROBLEM_JSON_CONTENT_TYPE, ParameterSource, ProblemDetails,
    ProducesMetadata, RequestBindingMetadata, RouteHandlerBuilder, RouteMetadata, SchemaMetadata,
};
pub use middleware::{Middleware, MiddlewareService, Next};
pub use problem::{
    ExceptionHandler, ExceptionHandlerFuture, ExceptionHandlerOptions, ProblemDetailsOptions,
};
pub use rate_limit::{
    ConcurrencyLimiter, ConcurrencyOptions, DEFAULT_MAX_RATE_LIMIT_PARTITIONS,
    FALLBACK_RATE_LIMIT_TIER, FixedWindowLimiter, FixedWindowOptions, RateLimitLease,
    RateLimitPolicy, RateLimitQuota, RateLimiter, RateLimiterOptions, SlidingWindowLimiter,
    SlidingWindowOptions, TieredRateLimitPolicy, TokenBucketLimiter, TokenBucketOptions,
};
pub use response::{IntoResponse, Json, Results, WebBody, WebResponse};
pub use router::{EndpointInfo, EndpointInvoker, Handler, RouteId, RouteMatch, Router};
pub use rustnx_hosting::CancellationToken;

/// The [`http`](https://docs.rs/http) crate RustNX is built on, so applications do not need their
/// own (possibly mismatched) `http` dependency: `rustnx::web::http::{Method, Uri, header, ...}`.
pub use http;
/// Common [`http`] types, re-exported for handlers and middleware.
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
pub use sse::{BoxSseStream, IntoSseEvent, IntoSseStream, SseEvent, SseResponse};

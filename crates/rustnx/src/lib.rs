//! Unified facade crate re-exporting RustNX runtime modules and extension traits.
//!
//! Enable only the features your application needs (for example `web`, `auth`, `health-checks`,
//! `data-postgres`, `data-sqlite`, `data-mysql`, or `full`).

pub use rustnx_hosting as hosting;

#[cfg(feature = "web")]
pub use rustnx_web as web;

#[cfg(feature = "auth")]
pub use rustnx_auth as auth;

#[cfg(feature = "data")]
pub use rustnx_data as data;

#[cfg(feature = "health-checks")]
pub use rustnx_health_checks as health_checks;

#[cfg(feature = "openapi")]
pub use rustnx_openapi as openapi;

#[cfg(feature = "resilience")]
pub use rustnx_resilience as resilience;

#[cfg(feature = "telemetry")]
pub use rustnx_telemetry as telemetry;

#[cfg(feature = "http")]
pub use rustnx_http as http;

/// Commonly used types and extension traits across enabled RustNX modules.
pub mod prelude {
    pub use crate::hosting::{
        BackgroundService, Configuration, Host, HostApplicationBuilder, HostOptions,
        HostServiceCollectionExt, HostedService, Options, OptionsServiceCollectionExt,
        ServiceCollection, ServiceLifetime, ServiceProvider, StartupValidator,
    };

    #[cfg(feature = "web")]
    pub use crate::web::{
        Asset, AssetProvider, EndpointFilter, FromBody, FromHeader, FromQuery, FromRoute,
        FromServices, FromServicesArc, HttpContext, IntoResponse, Json, Middleware, Next,
        ProblemDetails, Results, RouteGroup, StatusCode, WebApplication, WebApplicationBuilder,
        WebError, WebResponse, WebResult,
    };

    #[cfg(feature = "auth")]
    pub use crate::auth::{
        AuthRouteGroupExt, AuthRouteHandlerBuilderExt, AuthServiceCollectionExt,
        AuthWebApplicationExt, AuthenticationContextExt, AuthenticationProperties,
        AuthenticationService, AuthenticationTicket, ClaimsPrincipal, FromUser,
    };

    #[cfg(feature = "health-checks")]
    pub use crate::health_checks::{
        HealthCheck, HealthCheckContext, HealthCheckResult, HealthChecksServiceCollectionExt,
        HealthChecksWebApplicationExt, HealthStatus,
    };

    #[cfg(feature = "openapi")]
    pub use crate::openapi::{
        JsonSchema, OpenApiDocument, OpenApiEndpointDocs, OpenApiOptions, OpenApiRouteExt,
        OpenApiRouteGroupExt, OpenApiWebApplicationBuilderExt, OpenApiWebApplicationExt,
        PropertyDocs, RequestBodyDocs,
    };

    #[cfg(feature = "openapi-scalar")]
    pub use crate::openapi::{ScalarOptions, ScalarWebApplicationExt};

    #[cfg(feature = "data")]
    pub use crate::data::{
        DataServiceCollectionExt, DatabaseHealthCheck, DbContext, DbContextOptions, DbPool, DbSet,
        DbTransaction, Entity, QueryTrackingBehavior,
    };

    #[cfg(feature = "resilience")]
    pub use crate::resilience::{
        BackoffKind, CircuitBreakerHandle, CircuitBreakerMetrics, CircuitBreakerOptions,
        CircuitState, RateLimitCancelled, ResilienceContext, ResilienceError, ResiliencePipeline,
        ResilienceRegistry, ResilienceServiceCollectionExt, RetryOptions, TokenBucketRateLimiter,
        TokenBucketRateLimiterOptions,
    };

    #[cfg(feature = "http")]
    pub use crate::http::{
        HttpClient, HttpClientError, HttpClientOptions, HttpClientServiceCollectionExt, Transport,
    };

    #[cfg(feature = "telemetry")]
    pub use crate::telemetry::{
        MetricsRegistry, TelemetryLayer, TelemetryOptions, TelemetryServiceCollectionExt,
        TelemetrySpan, TelemetryStore, TelemetryWebApplicationExt, TraceContext, TraceParent,
    };
}

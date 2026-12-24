#![doc = include_str!("../README.md")]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use http::StatusCode;
use rustnx_hosting::{CancellationToken, ResolveContext, Result as DiResult, ServiceCollection};
use rustnx_web::{
    HttpContext, Results, RouteHandlerBuilder, WebApplication, WebResponse, WebResult,
};
use serde::Serialize;
use tokio::task::JoinSet;

/// Boxed future returned by [`HealthCheck::check`].
pub type HealthCheckFuture<'a> = Pin<Box<dyn Future<Output = HealthCheckResult> + Send + 'a>>;

/// Aggregate or individual health check status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unhealthy,
}

impl HealthStatus {
    /// Combines two statuses, keeping the worse severity (`Unhealthy > Degraded > Healthy`).
    pub fn combine(self, other: Self) -> Self {
        self.max(other)
    }
}

/// Result returned by a [`HealthCheck`].
#[derive(Debug, Clone, Serialize)]
pub struct HealthCheckResult {
    pub status: HealthStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, serde_json::Value>,
}

impl HealthCheckResult {
    pub fn healthy() -> Self {
        Self {
            status: HealthStatus::Healthy,
            description: None,
            error: None,
            data: BTreeMap::new(),
        }
    }

    pub fn degraded(description: impl Into<String>) -> Self {
        Self {
            status: HealthStatus::Degraded,
            description: Some(description.into()),
            error: None,
            data: BTreeMap::new(),
        }
    }

    pub fn unhealthy(description: impl Into<String>) -> Self {
        Self {
            status: HealthStatus::Unhealthy,
            description: Some(description.into()),
            error: None,
            data: BTreeMap::new(),
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }

    pub fn with_data(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        if let Ok(json_value) = serde_json::to_value(value) {
            self.data.insert(key.into(), json_value);
        }
        self
    }
}

/// Context passed to a [`HealthCheck`].
#[derive(Debug, Clone)]
pub struct HealthCheckContext {
    pub cancellation_token: CancellationToken,
}

/// A health probe evaluated by [`HealthCheckService`].
pub trait HealthCheck: Send + Sync {
    fn check(&self, context: HealthCheckContext) -> HealthCheckFuture<'_>;
}

struct FnHealthCheck<F>(F);

impl<F, Fut> HealthCheck for FnHealthCheck<F>
where
    F: Fn(HealthCheckContext) -> Fut + Send + Sync,
    Fut: Future<Output = HealthCheckResult> + Send + 'static,
{
    fn check(&self, context: HealthCheckContext) -> HealthCheckFuture<'_> {
        Box::pin((self.0)(context))
    }
}

/// Metadata and probe implementation for a registered health check.
#[derive(Clone)]
pub struct HealthCheckRegistration {
    pub name: String,
    pub tags: BTreeSet<String>,
    pub failure_status: HealthStatus,
    pub timeout: Option<Duration>,
    check: Arc<dyn HealthCheck>,
}

impl HealthCheckRegistration {
    pub fn new(name: impl Into<String>, check: Arc<dyn HealthCheck>) -> Self {
        Self {
            name: name.into(),
            tags: BTreeSet::new(),
            failure_status: HealthStatus::Unhealthy,
            timeout: None,
            check,
        }
    }

    pub fn with_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_failure_status(mut self, status: HealthStatus) -> Self {
        self.failure_status = status;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

type RegistrationFactory =
    Arc<dyn Fn(&mut ResolveContext<'_>) -> DiResult<HealthCheckRegistration> + Send + Sync>;

struct RegisteredHealthCheck(RegistrationFactory);

/// Single check entry in a [`HealthReport`].
#[derive(Debug, Clone, Serialize)]
pub struct HealthReportEntry {
    pub status: HealthStatus,
    pub duration_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
}

/// Aggregate result of evaluating registered health checks.
#[derive(Debug, Clone, Serialize)]
pub struct HealthReport {
    pub status: HealthStatus,
    pub total_duration_ms: f64,
    pub entries: BTreeMap<String, HealthReportEntry>,
}

/// Evaluates registered [`HealthCheck`] instances concurrently with optional tag filtering and timeouts.
#[derive(Clone)]
pub struct HealthCheckService {
    registrations: Vec<HealthCheckRegistration>,
}

impl HealthCheckService {
    pub fn new(registrations: Vec<HealthCheckRegistration>) -> Self {
        Self { registrations }
    }

    /// Evaluates all registered health checks.
    pub async fn check_health(&self, cancellation_token: CancellationToken) -> HealthReport {
        self.check_health_filtered(|_| true, cancellation_token)
            .await
    }

    /// Evaluates health checks matching `predicate`.
    pub async fn check_health_filtered<P>(
        &self,
        predicate: P,
        cancellation_token: CancellationToken,
    ) -> HealthReport
    where
        P: Fn(&HealthCheckRegistration) -> bool,
    {
        let start = Instant::now();
        let mut set = JoinSet::new();

        for reg in self.registrations.iter().filter(|r| predicate(r)).cloned() {
            let token = cancellation_token.child_token();
            set.spawn(async move {
                let check_start = Instant::now();
                let mut result = match reg.timeout {
                    Some(limit) => {
                        match tokio::time::timeout(
                            limit,
                            reg.check.check(HealthCheckContext {
                                cancellation_token: token,
                            }),
                        )
                        .await
                        {
                            Ok(res) => res,
                            Err(_) => HealthCheckResult {
                                status: reg.failure_status,
                                description: Some(format!(
                                    "health check '{}' timed out after {:?}",
                                    reg.name, limit
                                )),
                                error: Some("timeout".to_string()),
                                data: BTreeMap::new(),
                            },
                        }
                    }
                    None => {
                        reg.check
                            .check(HealthCheckContext {
                                cancellation_token: token,
                            })
                            .await
                    }
                };

                if result.status == HealthStatus::Unhealthy
                    && reg.failure_status != HealthStatus::Unhealthy
                {
                    result.status = reg.failure_status;
                }

                let duration_ms = check_start.elapsed().as_secs_f64() * 1000.0;
                (
                    reg.name,
                    HealthReportEntry {
                        status: result.status,
                        duration_ms,
                        description: result.description,
                        error: result.error,
                        data: result.data,
                        tags: reg.tags,
                    },
                )
            });
        }

        let mut overall = HealthStatus::Healthy;
        let mut entries = BTreeMap::new();
        while let Some(joined) = set.join_next().await {
            if let Ok((name, entry)) = joined {
                overall = overall.combine(entry.status);
                entries.insert(name, entry);
            }
        }

        HealthReport {
            status: overall,
            total_duration_ms: start.elapsed().as_secs_f64() * 1000.0,
            entries,
        }
    }
}

/// Fluent builder for registering health checks in [`ServiceCollection`].
pub struct HealthChecksBuilder<'a> {
    services: &'a mut ServiceCollection,
}

impl<'a> HealthChecksBuilder<'a> {
    /// Registers a [`HealthCheck`] instance by name.
    pub fn add_check<C>(self, name: impl Into<String>, check: C) -> Self
    where
        C: HealthCheck + 'static,
    {
        self.add_registration(HealthCheckRegistration::new(name, Arc::new(check)))
    }

    /// Registers a [`HealthCheckRegistration`] with custom tags, timeout, and failure status.
    pub fn add_registration(self, registration: HealthCheckRegistration) -> Self {
        self.services
            .add_instance(RegisteredHealthCheck(Arc::new(move |_| {
                Ok(registration.clone())
            })));
        self
    }

    /// Registers a closure-based async health check.
    pub fn add_fn_check<F, Fut>(self, name: impl Into<String>, check: F) -> Self
    where
        F: Fn(HealthCheckContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HealthCheckResult> + Send + 'static,
    {
        self.add_check(name, FnHealthCheck(check))
    }

    /// Registers a factory-resolved [`HealthCheck`] that can pull dependencies from DI.
    pub fn add_check_factory<F>(self, factory: F) -> Self
    where
        F: Fn(&mut ResolveContext<'_>) -> DiResult<HealthCheckRegistration> + Send + Sync + 'static,
    {
        self.services
            .add_instance(RegisteredHealthCheck(Arc::new(factory)));
        self
    }

    /// Returns the underlying [`ServiceCollection`].
    pub fn services(self) -> &'a mut ServiceCollection {
        self.services
    }
}

/// Extension methods on [`ServiceCollection`] for registering health checks.
pub trait HealthChecksServiceCollectionExt {
    /// Registers [`HealthCheckService`] and returns a [`HealthChecksBuilder`].
    fn add_health_checks(&mut self) -> HealthChecksBuilder<'_>;
}

impl HealthChecksServiceCollectionExt for ServiceCollection {
    fn add_health_checks(&mut self) -> HealthChecksBuilder<'_> {
        self.add_singleton(|ctx| {
            let factories = ctx.get_all::<RegisteredHealthCheck>()?;
            let mut registrations = Vec::with_capacity(factories.len());
            for factory in factories {
                registrations.push((factory.0)(ctx)?);
            }
            Ok(HealthCheckService::new(registrations))
        });
        HealthChecksBuilder { services: self }
    }
}

type PredicateFn = Arc<dyn Fn(&HealthCheckRegistration) -> bool + Send + Sync>;

/// Options controlling a mapped health check HTTP endpoint.
#[derive(Clone)]
#[non_exhaustive]
pub struct HealthCheckOptions {
    /// Optional predicate to filter which checks run (e.g. by tag).
    pub predicate: Option<PredicateFn>,
    /// HTTP status code for [`HealthStatus::Healthy`].
    pub healthy_status_code: StatusCode,
    /// HTTP status code for [`HealthStatus::Degraded`].
    pub degraded_status_code: StatusCode,
    /// HTTP status code for [`HealthStatus::Unhealthy`].
    pub unhealthy_status_code: StatusCode,
}

impl Default for HealthCheckOptions {
    fn default() -> Self {
        Self {
            predicate: None,
            healthy_status_code: StatusCode::OK,
            degraded_status_code: StatusCode::OK,
            unhealthy_status_code: StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

impl HealthCheckOptions {
    /// Filters checks to those containing `tag`.
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        let tag = tag.into();
        self.predicate = Some(Arc::new(move |reg| reg.tags.contains(&tag)));
        self
    }
}

/// Extension methods on [`WebApplication`] for mapping health check endpoints.
pub trait HealthChecksWebApplicationExt {
    /// Maps a `GET` health check endpoint at `path` with default options.
    fn map_health_checks(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>>;

    /// Maps a `GET` health check endpoint at `path` with custom [`HealthCheckOptions`].
    fn map_health_checks_with(
        &mut self,
        path: &str,
        options: HealthCheckOptions,
    ) -> WebResult<RouteHandlerBuilder<'_>>;
}

impl HealthChecksWebApplicationExt for WebApplication {
    fn map_health_checks(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>> {
        self.map_health_checks_with(path, HealthCheckOptions::default())
    }

    fn map_health_checks_with(
        &mut self,
        path: &str,
        options: HealthCheckOptions,
    ) -> WebResult<RouteHandlerBuilder<'_>> {
        self.map_get(path, move |ctx: HttpContext| {
            let options = options.clone();
            async move {
                let service = match ctx.services().get_optional::<HealthCheckService>()? {
                    Some(svc) => svc,
                    None => Arc::new(HealthCheckService::new(Vec::new())),
                };

                let report = match &options.predicate {
                    Some(predicate) => {
                        service
                            .check_health_filtered(
                                |reg| predicate(reg),
                                ctx.cancellation_token().clone(),
                            )
                            .await
                    }
                    None => service.check_health(ctx.cancellation_token().clone()).await,
                };

                let status = match report.status {
                    HealthStatus::Healthy => options.healthy_status_code,
                    HealthStatus::Degraded => options.degraded_status_code,
                    HealthStatus::Unhealthy => options.unhealthy_status_code,
                };

                let mut response: WebResponse = Results::json(status, &report)?;
                response.headers_mut().insert(
                    http::header::CACHE_CONTROL,
                    http::HeaderValue::from_static("no-store, no-cache"),
                );
                Ok(response)
            }
        })
    }
}

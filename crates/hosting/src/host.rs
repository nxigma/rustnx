use std::env;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::{
    CommandLineConfigurationProvider, Configuration, EnvironmentVariablesConfigurationProvider,
    JsonConfigurationProvider,
};
use crate::di::{
    ResolveContext, ServiceCollection, ServiceInstaller, ServiceProvider, ServiceProviderOptions,
};
use crate::error::{DiError, Result};
use crate::logging::{LoggingOptions, TracingLayerRegistration, init_logging_with_layers};
use crate::options::{Options, OptionsServiceCollectionExt, StartupValidator};

/// Boxed future returned by [`HostedService`] lifecycle methods.
pub type HostFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// Boxed `'static` future returned by [`BackgroundService::execute`].
pub type BackgroundFuture = Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>;

/// A long-running or lifecycle-managed service controlled by [`Host`].
pub trait HostedService: Send + Sync {
    /// Starts the service.
    ///
    /// Once this method has been started it must be cancellation-safe: if the future is
    /// cancelled, returns an error, or `startup_timeout` elapses, the service must release any
    /// resources it acquired before returning. The host only calls [`HostedService::stop`] for
    /// services whose `start` completed successfully, so partial state must be cleaned up by the
    /// service itself (for example with an RAII guard or [`AsyncDispose`](crate::AsyncDispose)).
    fn start(&self, cancellation_token: CancellationToken) -> HostFuture<'_>;

    /// Gracefully stops the service.
    ///
    /// Implementations should make this method idempotent and safe to call after a successful
    /// `start`. The host stops services in reverse registration order.
    fn stop(&self, cancellation_token: CancellationToken) -> HostFuture<'_>;
}

/// A background worker that runs continuously until `stopping_token` is cancelled.
pub trait BackgroundService: Send + Sync + 'static {
    /// Runs the background task until `stopping_token` is cancelled or work completes.
    ///
    /// Only this future is supervised by the host. Child tasks created with [`tokio::spawn`] are
    /// detached; implementations that spawn children should track them with
    /// [`tokio::task::JoinSet`] or [`tokio_util::task::TaskTracker`] and stop them when
    /// `stopping_token` is cancelled.
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture;
}

/// Behavior when a [`BackgroundService`] returns an error from [`BackgroundService::execute`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundServiceExceptionBehavior {
    /// Record the fatal error, request host shutdown, and return the error from [`Host::run`].
    #[default]
    StopHost,
    /// Log the error or panic and keep the host running.
    Ignore,
}

/// When a [`BackgroundService`] should be started again after it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestartPolicy {
    /// Never restart the service.
    #[default]
    Never,
    /// Restart only after an `Err` or panic.
    OnFailure,
    /// Restart after an `Err`, panic, or early normal completion.
    Always,
}

/// What to do when the restart budget is exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestartExhaustedBehavior {
    /// Record a fatal error, request host shutdown, and return the error from [`Host::run`].
    #[default]
    StopHost,
    /// Log the exhaustion and leave the worker stopped.
    LogOnly,
}

/// Restart backoff and retry budget for a [`BackgroundService`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BackoffOptions {
    /// Delay before the first restart.
    pub initial: Duration,
    /// Upper bound for the exponential delay.
    pub max: Duration,
    /// Multiplier applied after each consecutive restart.
    pub multiplier: f64,
    /// Add jitter to the delay so restarted workers do not synchronize.
    pub jitter: bool,
    /// Maximum consecutive restarts. `None` means unlimited.
    ///
    /// With [`Self::reset_after`] set, this is the number of restarts since the worker last
    /// ran for at least that duration. Without it, the budget lasts for the worker's lifetime.
    pub max_restarts: Option<usize>,
    /// A worker that runs for at least this long resets the restart budget and backoff.
    pub reset_after: Option<Duration>,
}

impl Default for BackoffOptions {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
            multiplier: 2.0,
            jitter: true,
            max_restarts: Some(5),
            reset_after: Some(Duration::from_secs(60)),
        }
    }
}

/// Supervision policy for a [`BackgroundService`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BackgroundServiceOptions {
    /// Behavior for an `Err` or panic when a restart will not be attempted.
    pub on_error: BackgroundServiceExceptionBehavior,
    /// Treat `Ok(())` before shutdown as a fatal condition and stop the host.
    pub stop_host_on_completion: bool,
    /// Which outcomes should be restarted.
    pub restart: RestartPolicy,
    /// Restart delay and retry budget.
    pub backoff: BackoffOptions,
    /// Behavior when the restart budget is exhausted.
    pub on_exhausted: RestartExhaustedBehavior,
}

impl Default for BackgroundServiceOptions {
    fn default() -> Self {
        Self {
            on_error: BackgroundServiceExceptionBehavior::StopHost,
            stop_host_on_completion: false,
            restart: RestartPolicy::Never,
            backoff: BackoffOptions::default(),
            on_exhausted: RestartExhaustedBehavior::StopHost,
        }
    }
}

impl BackgroundServiceOptions {
    fn validate(&self) -> Result<()> {
        if self.on_error == BackgroundServiceExceptionBehavior::StopHost
            && self.restart == RestartPolicy::OnFailure
        {
            return Err(DiError::Host(
                "RestartPolicy::OnFailure requires on_error = Ignore; StopHost takes precedence"
                    .to_string(),
            ));
        }
        if !self.backoff.multiplier.is_finite() || self.backoff.multiplier < 1.0 {
            return Err(DiError::Host(
                "background service backoff multiplier must be finite and >= 1.0".to_string(),
            ));
        }
        if self.backoff.initial > self.backoff.max {
            return Err(DiError::Host(
                "background service backoff initial delay cannot exceed max delay".to_string(),
            ));
        }
        Ok(())
    }
}

/// Options controlling [`Host`] lifecycle behavior.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HostOptions {
    /// Maximum duration to wait for all hosted services to start (`None` disables the limit).
    ///
    /// This is a single deadline shared by the whole startup phase, not a per-service timeout.
    pub startup_timeout: Option<Duration>,
    /// Maximum duration to wait for each hosted service to stop, and for provider disposal.
    ///
    /// Each service receives its own timeout, and every started service is attempted in reverse
    /// registration order even if an earlier stop hangs or fails. Provider disposal is a separate
    /// phase with the same timeout.
    pub shutdown_timeout: Duration,
    /// Default error/panic behavior for services registered with
    /// [`HostServiceCollectionExt::add_background_service`].
    ///
    /// Services registered with `add_background_service_with_options` use their explicit
    /// [`BackgroundServiceOptions::on_error`] instead.
    pub background_service_exception_behavior: BackgroundServiceExceptionBehavior,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            startup_timeout: Some(Duration::from_secs(30)),
            shutdown_timeout: Duration::from_secs(30),
            background_service_exception_behavior: BackgroundServiceExceptionBehavior::StopHost,
        }
    }
}

/// Information about the hosting environment.
#[derive(Debug, Clone)]
pub struct HostEnvironment {
    /// Current environment name (e.g., `"Development"`, `"Staging"`, `"Production"`).
    pub environment_name: String,
    /// Application name.
    pub application_name: String,
    /// Root directory for content and configuration files.
    pub content_root_path: PathBuf,
}

impl HostEnvironment {
    /// Returns `true` if `environment_name` is `"Development"` (case-insensitive).
    pub fn is_development(&self) -> bool {
        self.environment_name.eq_ignore_ascii_case("Development")
    }

    /// Returns `true` if `environment_name` is `"Staging"` (case-insensitive).
    pub fn is_staging(&self) -> bool {
        self.environment_name.eq_ignore_ascii_case("Staging")
    }

    /// Returns `true` if `environment_name` is `"Production"` (case-insensitive).
    pub fn is_production(&self) -> bool {
        self.environment_name.eq_ignore_ascii_case("Production")
    }
}

#[derive(Default)]
struct LifetimeState {
    started: CancellationToken,
    stopping: CancellationToken,
    stopped: CancellationToken,
    fatal_error: Mutex<Option<String>>,
}

/// Allows services to observe and trigger application lifecycle events.
#[derive(Clone, Default)]
pub struct HostApplicationLifetime {
    inner: Arc<LifetimeState>,
}

impl HostApplicationLifetime {
    /// Creates a new [`HostApplicationLifetime`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Triggered after all hosted services have started.
    pub fn application_started(&self) -> &CancellationToken {
        &self.inner.started
    }

    /// Triggered when the host begins shutting down.
    pub fn application_stopping(&self) -> &CancellationToken {
        &self.inner.stopping
    }

    /// Triggered after all hosted services have stopped.
    pub fn application_stopped(&self) -> &CancellationToken {
        &self.inner.stopped
    }

    /// Requests a graceful host shutdown.
    pub fn stop_application(&self) {
        self.inner.stopping.cancel();
    }

    fn report_fatal_error(&self, message: String) {
        let mut guard = self
            .inner
            .fatal_error
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            *guard = Some(message);
        }
        drop(guard);
        self.inner.stopping.cancel();
    }

    /// Takes and clears the first fatal error reported by a background service, if any.
    pub fn take_fatal_error(&self) -> Option<DiError> {
        self.inner
            .fatal_error
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .map(DiError::Host)
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct BackgroundServiceAdapter<T: BackgroundService> {
    service: Arc<T>,
    lifetime: HostApplicationLifetime,
    options: BackgroundServiceOptions,
    state: Mutex<Option<BackgroundTaskState>>,
}

struct BackgroundTaskState {
    stopping_token: CancellationToken,
    handle: JoinHandle<Result<()>>,
}

impl<T: BackgroundService> HostedService for BackgroundServiceAdapter<T> {
    fn start(&self, cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            if cancellation_token.is_cancelled() {
                return Err(DiError::Host("host start cancelled".to_string()));
            }
            let stopping_token = CancellationToken::new();
            let task_token = stopping_token.clone();
            let service = Arc::clone(&self.service);
            let lifetime = self.lifetime.clone();
            let options = self.options.clone();

            let handle = tokio::spawn(run_supervised_background_service(
                service, lifetime, options, task_token,
            ));

            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            *guard = Some(BackgroundTaskState {
                stopping_token,
                handle,
            });
            Ok(())
        })
    }

    fn stop(&self, cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            let task_state = {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                guard.take()
            };
            let Some(task_state) = task_state else {
                return Ok(());
            };
            task_state.stopping_token.cancel();

            let mut handle = AbortOnDrop(task_state.handle);
            tokio::select! {
                res = &mut handle.0 => match res {
                    Ok(outcome) => outcome,
                    Err(join_err) if join_err.is_panic() => {
                        Err(DiError::Host(format!("background service panicked: {join_err}")))
                    }
                    Err(_) => Ok(()),
                },
                _ = cancellation_token.cancelled() => {
                    handle.0.abort();
                    Err(DiError::Host("background service stop timed out".to_string()))
                }
            }
        })
    }
}

async fn run_supervised_background_service<T: BackgroundService>(
    service: Arc<T>,
    lifetime: HostApplicationLifetime,
    options: BackgroundServiceOptions,
    stopping_token: CancellationToken,
) -> Result<()> {
    let mut consecutive_restarts = 0usize;
    let mut delay = options.backoff.initial;

    loop {
        if stopping_token.is_cancelled() {
            return Ok(());
        }

        let started_at = tokio::time::Instant::now();
        let worker = tokio::spawn({
            let service = Arc::clone(&service);
            let token = stopping_token.clone();
            async move { service.execute(token).await }
        });
        let mut worker = AbortOnDrop(worker);
        let outcome = (&mut worker.0).await;

        if stopping_token.is_cancelled() {
            tracing::debug!("background service stopped");
            return Ok(());
        }

        let ran_for = started_at.elapsed();
        if options
            .backoff
            .reset_after
            .is_some_and(|reset_after| ran_for >= reset_after)
        {
            consecutive_restarts = 0;
            delay = options.backoff.initial;
        }

        let restart = match outcome {
            Ok(Ok(())) => {
                if options.stop_host_on_completion {
                    let msg = "background service completed before shutdown".to_string();
                    tracing::error!(error = %msg, "background service completed before shutdown");
                    lifetime.report_fatal_error(msg.clone());
                    return Err(DiError::Host(msg));
                }
                match options.restart {
                    RestartPolicy::Always => {
                        tracing::info!("background service completed; restarting");
                        true
                    }
                    RestartPolicy::Never | RestartPolicy::OnFailure => {
                        tracing::warn!(
                            "background service completed before shutdown; the host will keep running"
                        );
                        return Ok(());
                    }
                }
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if options.on_error == BackgroundServiceExceptionBehavior::StopHost {
                    tracing::error!(error = %msg, "background service failed");
                    lifetime.report_fatal_error(msg.clone());
                    return Err(DiError::Host(msg));
                }
                tracing::error!(error = %msg, "background service failed (ignored)");
                matches!(
                    options.restart,
                    RestartPolicy::OnFailure | RestartPolicy::Always
                )
            }
            Err(join_err) if join_err.is_panic() => {
                let msg = format!("background service panicked: {join_err}");
                if options.on_error == BackgroundServiceExceptionBehavior::StopHost {
                    tracing::error!(error = %msg, "background service panicked");
                    lifetime.report_fatal_error(msg.clone());
                    return Err(DiError::Host(msg));
                }
                tracing::error!(error = %msg, "background service panicked (ignored)");
                matches!(
                    options.restart,
                    RestartPolicy::OnFailure | RestartPolicy::Always
                )
            }
            Err(join_err) => {
                tracing::warn!(
                    error = %join_err,
                    "background service was cancelled unexpectedly"
                );
                return Ok(());
            }
        };

        if !restart {
            return Ok(());
        }

        let next_restart = consecutive_restarts + 1;
        if let Some(max_restarts) = options.backoff.max_restarts
            && next_restart > max_restarts
        {
            let msg = format!(
                "background service exceeded its restart budget of {max_restarts} consecutive restart(s)"
            );
            match options.on_exhausted {
                RestartExhaustedBehavior::StopHost => {
                    tracing::error!(error = %msg, "background service restart budget exhausted");
                    lifetime.report_fatal_error(msg.clone());
                    return Err(DiError::Host(msg));
                }
                RestartExhaustedBehavior::LogOnly => {
                    tracing::error!(
                        error = %msg,
                        "background service restart budget exhausted (ignored)"
                    );
                    return Ok(());
                }
            }
        }
        consecutive_restarts = next_restart;

        let wait = backoff_delay(&options.backoff, delay);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = stopping_token.cancelled() => return Ok(()),
        }
        delay = next_backoff(&options.backoff, delay);
    }
}

fn backoff_delay(options: &BackoffOptions, delay: Duration) -> Duration {
    let capped = delay.min(options.max);
    if !options.jitter {
        return capped;
    }

    let max_seconds = options.max.as_secs_f64();
    let seconds = (capped.as_secs_f64() * (0.5 + fastrand::f64())).min(max_seconds);
    Duration::from_secs_f64(seconds)
}

fn next_backoff(options: &BackoffOptions, delay: Duration) -> Duration {
    let max_seconds = options.max.as_secs_f64();
    let seconds = delay.as_secs_f64() * options.multiplier;
    if seconds.is_finite() && seconds < max_seconds {
        Duration::from_secs_f64(seconds)
    } else {
        options.max
    }
}

/// Extension methods on [`ServiceCollection`] for registering hosted and background services.
pub trait HostServiceCollectionExt {
    /// Registers a [`HostedService`] factory as a singleton.
    fn add_hosted_service<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: HostedService + 'static,
        F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static;

    /// Registers an existing [`HostedService`] instance.
    fn add_hosted_service_instance<T>(&mut self, service: T) -> &mut Self
    where
        T: HostedService + 'static;

    /// Registers a [`BackgroundService`] factory as a hosted service.
    ///
    /// Uses the host-wide [`HostOptions::background_service_exception_behavior`] and
    /// [`BackgroundServiceOptions::default()`] supervision policy.
    fn add_background_service<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: BackgroundService,
        F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static;

    /// Registers a [`BackgroundService`] factory with a supervision policy configured on top
    /// of the [`BackgroundServiceOptions`] defaults.
    fn add_background_service_with_options<T, F>(
        &mut self,
        configure: impl FnOnce(&mut BackgroundServiceOptions),
        factory: F,
    ) -> &mut Self
    where
        T: BackgroundService,
        F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static;
}

impl HostServiceCollectionExt for ServiceCollection {
    fn add_hosted_service<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: HostedService + 'static,
        F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_singleton_arc::<dyn HostedService, _>(move |ctx| Ok(Arc::new(factory(ctx)?)))
    }

    fn add_hosted_service_instance<T>(&mut self, service: T) -> &mut Self
    where
        T: HostedService + 'static,
    {
        self.add_instance_arc::<dyn HostedService>(Arc::new(service))
    }

    fn add_background_service<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: BackgroundService,
        F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_singleton_arc::<dyn HostedService, _>(move |ctx| {
            let options = BackgroundServiceOptions {
                on_error: ctx
                    .get_optional::<Options<HostOptions>>()?
                    .map(|o| o.background_service_exception_behavior)
                    .unwrap_or_default(),
                ..Default::default()
            };
            build_background_service(ctx, options, &factory)
        })
    }

    fn add_background_service_with_options<T, F>(
        &mut self,
        configure: impl FnOnce(&mut BackgroundServiceOptions),
        factory: F,
    ) -> &mut Self
    where
        T: BackgroundService,
        F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static,
    {
        let mut options = BackgroundServiceOptions::default();
        configure(&mut options);
        self.add_singleton_arc::<dyn HostedService, _>(move |ctx| {
            build_background_service(ctx, options.clone(), &factory)
        })
    }
}

fn build_background_service<T, F>(
    ctx: &mut ResolveContext<'_>,
    options: BackgroundServiceOptions,
    factory: &F,
) -> Result<Arc<dyn HostedService>>
where
    T: BackgroundService,
    F: Fn(&mut ResolveContext<'_>) -> Result<T> + Send + Sync + 'static,
{
    options.validate()?;
    let service = Arc::new(factory(ctx)?);
    let lifetime = ctx
        .get_optional::<HostApplicationLifetime>()?
        .map(|a| (*a).clone())
        .unwrap_or_default();
    Ok(Arc::new(BackgroundServiceAdapter {
        service,
        lifetime,
        options,
        state: Mutex::new(None),
    }))
}

/// Options for initializing [`HostApplicationBuilder`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct HostApplicationBuilderSettings {
    /// Command-line arguments to load into configuration.
    pub args: Vec<String>,
    /// Override for the application name.
    pub application_name: Option<String>,
    /// Override for the environment name.
    pub environment_name: Option<String>,
    /// Override for the content root directory.
    pub content_root_path: Option<PathBuf>,
    /// Optional prefix filter for environment variable configuration.
    pub env_prefix: Option<String>,
}

/// Builder for configuring services, configuration, and host options before building [`Host`].
pub struct HostApplicationBuilder {
    /// Layered application configuration.
    pub configuration: Configuration,
    /// Dependency injection service collection.
    pub services: ServiceCollection,
    /// Hosting environment metadata.
    pub environment: HostEnvironment,
}

impl Default for HostApplicationBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl HostApplicationBuilder {
    /// Creates a new [`HostApplicationBuilder`] with default settings.
    pub fn new() -> Self {
        Self::from_settings(HostApplicationBuilderSettings::default())
    }

    /// Creates a new [`HostApplicationBuilder`] with command-line arguments.
    pub fn with_args<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let args = args.into_iter().map(Into::into).collect();
        Self::with_settings(|settings| settings.args = args)
    }

    /// Creates a new [`HostApplicationBuilder`], configuring its settings on top of the
    /// defaults:
    ///
    /// ```no_run
    /// # use rustnx_hosting::HostApplicationBuilder;
    /// let builder = HostApplicationBuilder::with_settings(|settings| {
    ///     settings.environment_name = Some("Staging".to_string());
    /// });
    /// ```
    pub fn with_settings(configure: impl FnOnce(&mut HostApplicationBuilderSettings)) -> Self {
        let mut settings = HostApplicationBuilderSettings::default();
        configure(&mut settings);
        Self::from_settings(settings)
    }

    fn from_settings(settings: HostApplicationBuilderSettings) -> Self {
        let content_root_path = settings
            .content_root_path
            .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let environment_name = settings
            .environment_name
            .or_else(|| env::var("RUSTNX_ENVIRONMENT").ok())
            .or_else(|| env::var("ENVIRONMENT").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Production".to_string());

        let application_name = settings
            .application_name
            .or_else(|| {
                content_root_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "app".to_string());

        let environment = HostEnvironment {
            environment_name,
            application_name,
            content_root_path: content_root_path.clone(),
        };

        let configuration = Configuration::new();
        let _ = configuration.add_provider(JsonConfigurationProvider::new(
            content_root_path.join("appsettings.json"),
            true,
        ));
        let env_file = format!("appsettings.{}.json", environment.environment_name);
        let _ = configuration.add_provider(JsonConfigurationProvider::new(
            content_root_path.join(env_file),
            true,
        ));
        let env_provider = match settings.env_prefix {
            Some(prefix) => EnvironmentVariablesConfigurationProvider::with_prefix(prefix),
            None => EnvironmentVariablesConfigurationProvider::new(),
        };
        let _ = configuration.add_provider(env_provider);
        if !settings.args.is_empty() {
            let _ =
                configuration.add_provider(CommandLineConfigurationProvider::new(settings.args));
        }

        let mut services = ServiceCollection::new();
        services.add_options::<HostOptions>();

        Self {
            configuration,
            services,
            environment,
        }
    }

    /// Runs a [`ServiceInstaller`] (or batch of installers) with this builder's [`Configuration`].
    pub fn install(&mut self, installer: impl ServiceInstaller) -> &mut Self {
        self.services
            .install_with_config(installer, &self.configuration);
        self
    }

    /// Runs a [`ServiceInstaller`] (or batch of installers) with an explicit [`Configuration`].
    pub fn install_with_config(
        &mut self,
        installer: impl ServiceInstaller,
        configuration: &Configuration,
    ) -> &mut Self {
        self.services.install_with_config(installer, configuration);
        self
    }

    /// Builds the [`Host`] after registering core host services and validating DI registrations.
    pub fn build(mut self) -> Result<Host> {
        let lifetime = HostApplicationLifetime::new();
        let logging_options = LoggingOptions::from_configuration(&self.configuration);

        self.services.add_instance(logging_options.clone());
        self.services.add_instance(self.configuration.clone());
        self.services.add_instance(self.environment.clone());
        self.services.add_instance(lifetime.clone());

        let provider = self.services.build_with_options(ServiceProviderOptions {
            validate_on_build: true,
        })?;

        let layers = provider
            .get_all::<TracingLayerRegistration>()
            .unwrap_or_default()
            .into_iter()
            .map(|registration| (registration.0)())
            .collect();
        let _ = init_logging_with_layers(&logging_options, layers);

        Ok(Host {
            provider,
            configuration: self.configuration,
            environment: self.environment,
            lifetime,
            state: HostState::Created,
            started_services: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostState {
    Created,
    Starting,
    Running,
    Stopping,
    Stopped,
}

/// Manages startup validation, [`HostedService`] lifecycle, graceful shutdown, and disposal.
pub struct Host {
    provider: ServiceProvider,
    configuration: Configuration,
    environment: HostEnvironment,
    lifetime: HostApplicationLifetime,
    state: HostState,
    started_services: Vec<Arc<dyn HostedService>>,
}

impl Host {
    /// Returns the root [`ServiceProvider`].
    pub fn services(&self) -> &ServiceProvider {
        &self.provider
    }

    /// Returns the application [`Configuration`].
    pub fn configuration(&self) -> &Configuration {
        &self.configuration
    }

    /// Returns the [`HostEnvironment`].
    pub fn environment(&self) -> &HostEnvironment {
        &self.environment
    }

    /// Returns the [`HostApplicationLifetime`].
    pub fn lifetime(&self) -> &HostApplicationLifetime {
        &self.lifetime
    }

    fn host_options(&self) -> HostOptions {
        self.provider
            .get_optional::<Options<HostOptions>>()
            .ok()
            .flatten()
            .map(|o| o.value().clone())
            .unwrap_or_default()
    }

    async fn dispose_provider_with_timeout(&self, timeout: Duration) -> Result<()> {
        match tokio::time::timeout(timeout, self.provider.dispose()).await {
            Ok(result) => result,
            Err(_) => Err(DiError::Host(
                "service provider dispose timed out".to_string(),
            )),
        }
    }

    /// Runs startup validators and starts all registered [`HostedService`] instances.
    ///
    /// If any validator or service fails, already-started services are stopped in reverse order
    /// and the service provider is disposed before returning the error.
    pub async fn start(&mut self) -> Result<()> {
        if self.state != HostState::Created {
            return Err(DiError::Host(format!(
                "host cannot start from state {:?}",
                self.state
            )));
        }
        self.state = HostState::Starting;

        let options = self.host_options();

        let validators = match self.provider.get_all_arc::<dyn StartupValidator>() {
            Ok(v) => v,
            Err(err) => {
                self.state = HostState::Stopped;
                let _ = self
                    .dispose_provider_with_timeout(options.shutdown_timeout)
                    .await;
                return Err(err);
            }
        };

        for validator in validators {
            if let Err(err) = validator.validate() {
                self.state = HostState::Stopped;
                let _ = self
                    .dispose_provider_with_timeout(options.shutdown_timeout)
                    .await;
                return Err(err);
            }
        }

        let services = match self.provider.get_all_arc::<dyn HostedService>() {
            Ok(s) => s,
            Err(err) => {
                self.state = HostState::Stopped;
                let _ = self
                    .dispose_provider_with_timeout(options.shutdown_timeout)
                    .await;
                return Err(err);
            }
        };

        let start_token = CancellationToken::new();
        let start_deadline = options
            .startup_timeout
            .map(|limit| tokio::time::Instant::now() + limit);
        let start_timer = start_deadline.map(|deadline| {
            let token = start_token.clone();
            tokio::spawn(async move {
                tokio::time::sleep_until(deadline).await;
                token.cancel();
            })
        });

        for service in services {
            let start_result = match start_deadline {
                Some(deadline) => {
                    match tokio::time::timeout_at(deadline, service.start(start_token.clone()))
                        .await
                    {
                        Ok(res) => res,
                        Err(_) => {
                            start_token.cancel();
                            Err(DiError::Host("hosted service start timed out".to_string()))
                        }
                    }
                }
                None => service.start(start_token.clone()).await,
            };

            if let Err(err) = start_result {
                if let Some(timer) = start_timer {
                    timer.abort();
                }
                let _ = self.stop_started_services(options.shutdown_timeout).await;
                self.state = HostState::Stopped;
                let _ = self
                    .dispose_provider_with_timeout(options.shutdown_timeout)
                    .await;
                return Err(err);
            }
            self.started_services.push(service);
        }

        if let Some(timer) = start_timer {
            timer.abort();
        }

        self.state = HostState::Running;
        self.lifetime.inner.started.cancel();
        Ok(())
    }

    /// Stops all started [`HostedService`] instances in reverse order and disposes the provider.
    pub async fn stop(&mut self) -> Result<()> {
        let timeout = self.host_options().shutdown_timeout;
        match self.state {
            HostState::Stopped => return Ok(()),
            HostState::Created => {
                self.state = HostState::Stopped;
                self.lifetime.inner.stopped.cancel();
                return self.dispose_provider_with_timeout(timeout).await;
            }
            HostState::Starting | HostState::Running | HostState::Stopping => {}
        }

        self.state = HostState::Stopping;
        self.lifetime.inner.stopping.cancel();

        let mut first_error = self.stop_started_services(timeout).await.err();
        self.lifetime.inner.stopped.cancel();
        self.state = HostState::Stopped;

        if let Err(err) = self.dispose_provider_with_timeout(timeout).await
            && first_error.is_none()
        {
            first_error = Some(err);
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Starts the host, waits for shutdown signal (`SIGINT`/`SIGTERM` or `stop_application()`),
    /// and performs graceful shutdown.
    pub async fn run(&mut self) -> Result<()> {
        self.start().await?;
        wait_for_shutdown(&self.lifetime).await;
        let stop_result = self.stop().await;
        if let Some(fatal) = self.lifetime.take_fatal_error() {
            return Err(fatal);
        }
        stop_result
    }

    async fn stop_started_services(&mut self, timeout: Duration) -> Result<()> {
        let mut first_error: Option<DiError> = None;
        let mut timed_out = 0usize;

        while let Some(service) = self.started_services.pop() {
            let stop_token = CancellationToken::new();
            let result = tokio::select! {
                result = service.stop(stop_token.clone()) => Some(result),
                _ = tokio::time::sleep(timeout) => {
                    stop_token.cancel();
                    None
                }
            };

            match result {
                Some(Ok(())) => {}
                Some(Err(err)) => {
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
                None => {
                    timed_out += 1;
                    if first_error.is_none() {
                        first_error =
                            Some(DiError::Host("hosted service stop timed out".to_string()));
                    }
                }
            }
        }

        if timed_out > 0 {
            tracing::warn!(
                timed_out,
                "hosted services did not stop before their individual timeout"
            );
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

async fn wait_for_shutdown(lifetime: &HostApplicationLifetime) {
    let signal = shutdown_signal();
    tokio::select! {
        _ = lifetime.application_stopping().cancelled() => {}
        _ = signal => {}
    }
}

/// Returns a future that completes when the process receives a shutdown signal.
///
/// On Unix this is `SIGINT` (Ctrl+C) or `SIGTERM` (sent by Docker, Kubernetes, systemd);
/// elsewhere it is Ctrl+C. The OS signal handlers are registered when this function is
/// called, not when the future is first polled, so a signal delivered after the call
/// returns is never missed. Must be called from within a Tokio runtime.
pub fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{Signal, SignalKind, signal};

        async fn recv(signal: Option<Signal>) {
            match signal {
                Some(mut signal) => {
                    signal.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        }

        let sigint = signal(SignalKind::interrupt()).ok();
        let sigterm = signal(SignalKind::terminate()).ok();
        async move {
            tokio::select! {
                _ = recv(sigint) => {}
                _ = recv(sigterm) => {}
            }
        }
    }
    #[cfg(not(unix))]
    {
        async {
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

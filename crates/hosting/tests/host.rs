use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnx_hosting::{
    AsyncDispose, BackgroundFuture, BackgroundService, BackgroundServiceExceptionBehavior,
    BackgroundServiceOptions, CancellationToken, DiError, DisposeFuture, HostApplicationBuilder,
    HostApplicationBuilderSettings, HostApplicationLifetime, HostFuture, HostOptions,
    HostServiceCollectionExt, HostedService, OptionsServiceCollectionExt, RestartExhaustedBehavior,
    RestartPolicy,
};
use serde::Deserialize;

struct RecordingHostedService {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    fail_on_start: bool,
}

impl HostedService for RecordingHostedService {
    fn start(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("start:{}", self.name));
            if self.fail_on_start {
                return Err(DiError::Host(format!("{} failed to start", self.name)));
            }
            Ok(())
        })
    }

    fn stop(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("stop:{}", self.name));
            Ok(())
        })
    }
}

struct DisposableResource {
    log: Arc<Mutex<Vec<String>>>,
}

impl AsyncDispose for DisposableResource {
    fn dispose(&self) -> DisposeFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push("dispose".to_string());
            Ok(())
        })
    }
}

#[tokio::test]
async fn host_starts_and_stops_services_in_order_and_disposes_provider() {
    let log = Arc::new(Mutex::new(Vec::new()));

    let mut builder = HostApplicationBuilder::new();
    let log1 = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "first",
            log: log1,
            fail_on_start: false,
        });
    let log2 = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "second",
            log: log2,
            fail_on_start: false,
        });
    let log_disp = Arc::clone(&log);
    builder.services.add_singleton_disposable(move |_| {
        Ok(DisposableResource {
            log: Arc::clone(&log_disp),
        })
    });

    let mut host = builder.build().unwrap();
    let _ = host.services().get::<DisposableResource>().unwrap();

    host.start().await.unwrap();
    assert!(host.lifetime().application_started().is_cancelled());
    assert!(!host.lifetime().application_stopping().is_cancelled());

    host.stop().await.unwrap();
    assert!(host.lifetime().application_stopped().is_cancelled());

    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "start:first",
            "start:second",
            "stop:second",
            "stop:first",
            "dispose",
        ]
    );
}

#[tokio::test]
async fn host_rolls_back_started_services_when_later_service_fails_to_start() {
    let log = Arc::new(Mutex::new(Vec::new()));

    let mut builder = HostApplicationBuilder::new();
    let log1 = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "first",
            log: log1,
            fail_on_start: false,
        });
    let log2 = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "second",
            log: log2,
            fail_on_start: true,
        });

    let mut host = builder.build().unwrap();
    let err = host.start().await.unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("second failed to start")));

    assert_eq!(
        *log.lock().unwrap(),
        vec!["start:first", "start:second", "stop:first"]
    );
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AppSettings {
    port: u16,
}

struct FailingStartupValidator;

impl rustnx_hosting::StartupValidator for FailingStartupValidator {
    fn validate(&self) -> rustnx_hosting::Result<()> {
        Err(DiError::OptionsValidation(
            "startup check failed".to_string(),
        ))
    }
}

#[tokio::test]
async fn host_runs_startup_validators_before_starting_services() {
    let log = Arc::new(Mutex::new(Vec::new()));

    let mut builder = HostApplicationBuilder::new();
    builder
        .services
        .add_instance_arc::<dyn rustnx_hosting::StartupValidator>(Arc::new(
            FailingStartupValidator,
        ));

    let log1 = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "worker",
            log: log1,
            fail_on_start: false,
        });

    let mut host = builder.build().unwrap();
    let err = host.start().await.unwrap_err();
    assert!(matches!(err, DiError::OptionsValidation(msg) if msg.contains("startup check failed")));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn builder_validate_on_build_catches_invalid_options() {
    let mut builder = HostApplicationBuilder::new();
    builder
        .services
        .add_options::<AppSettings>()
        .validate(|s| {
            if s.port == 0 {
                Err("port must be set".to_string())
            } else {
                Ok(())
            }
        })
        .validate_on_start();

    let err = builder.build().err().unwrap();
    assert!(matches!(err, DiError::OptionsValidation(msg) if msg.contains("port must be set")));
}

struct GracefulWorker {
    lifetime: HostApplicationLifetime,
    ran: Arc<Mutex<bool>>,
}

impl BackgroundService for GracefulWorker {
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture {
        let lifetime = self.lifetime.clone();
        let ran = Arc::clone(&self.ran);
        Box::pin(async move {
            *ran.lock().unwrap() = true;
            lifetime.stop_application();
            stopping_token.cancelled().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn background_service_runs_and_stops_on_application_shutdown() {
    let ran = Arc::new(Mutex::new(false));
    let mut builder = HostApplicationBuilder::new();
    let ran_clone = Arc::clone(&ran);
    builder.services.add_background_service(move |ctx| {
        let lifetime = (*ctx.get::<HostApplicationLifetime>()?).clone();
        Ok(GracefulWorker {
            lifetime,
            ran: Arc::clone(&ran_clone),
        })
    });

    let mut host = builder.build().unwrap();
    host.run().await.unwrap();
    assert!(*ran.lock().unwrap());
}

struct FailingWorker;

impl BackgroundService for FailingWorker {
    fn execute(&self, _stopping_token: CancellationToken) -> BackgroundFuture {
        Box::pin(async move { Err(DiError::Host("worker exploded".to_string())) })
    }
}

#[tokio::test]
async fn background_service_fatal_error_stops_host_and_propagates_from_run() {
    let mut builder = HostApplicationBuilder::new();
    builder
        .services
        .add_background_service(|_| Ok(FailingWorker));

    let mut host = builder.build().unwrap();
    let err = host.run().await.unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("worker exploded")));
}

#[tokio::test]
async fn background_service_error_can_be_ignored_via_host_options() {
    let mut builder = HostApplicationBuilder::new();
    builder.services.configure_options::<HostOptions, _>(|o| {
        o.background_service_exception_behavior = BackgroundServiceExceptionBehavior::Ignore;
        o.shutdown_timeout = Duration::from_secs(2);
    });
    builder
        .services
        .add_background_service(|_| Ok(FailingWorker));

    let mut host = builder.build().unwrap();
    let lifetime = host.lifetime().clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        lifetime.stop_application();
    });

    host.run().await.unwrap();
}

#[tokio::test]
async fn builder_loads_appsettings_and_cli_args() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("appsettings.json"),
        r#"{"App": {"Name": "from-json", "Port": 5000}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("appsettings.Staging.json"),
        r#"{"App": {"Port": 6000}}"#,
    )
    .unwrap();

    let builder = HostApplicationBuilder::with_settings({
        let mut settings = HostApplicationBuilderSettings::default();
        settings.args = vec!["--App:Port=7000".to_string()];
        settings.environment_name = Some("Staging".to_string());
        settings.content_root_path = Some(dir.path().to_path_buf());
        settings
    });

    assert!(builder.environment.is_staging());
    assert_eq!(
        builder.configuration.get_string("App:Name").as_deref(),
        Some("from-json")
    );
    assert_eq!(
        builder.configuration.get_string("App:Port").as_deref(),
        Some("7000")
    );
}

struct PanickingWorker;

impl BackgroundService for PanickingWorker {
    fn execute(&self, _stopping_token: CancellationToken) -> BackgroundFuture {
        Box::pin(async move {
            if true {
                panic!("background worker panicked unexpectedly");
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn background_service_panic_stops_host_and_propagates_error() {
    let mut builder = HostApplicationBuilder::new();
    builder
        .services
        .add_background_service(|_| Ok(PanickingWorker));

    let mut host = builder.build().unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop when background service panicked")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("panicked")));
}

#[tokio::test]
async fn background_service_panic_can_be_ignored_via_host_options() {
    let mut builder = HostApplicationBuilder::new();
    builder.services.configure_options::<HostOptions, _>(|o| {
        o.background_service_exception_behavior = BackgroundServiceExceptionBehavior::Ignore;
        o.shutdown_timeout = Duration::from_secs(2);
    });
    builder
        .services
        .add_background_service(|_| Ok(PanickingWorker));

    let mut host = builder.build().unwrap();
    let lifetime = host.lifetime().clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!lifetime.application_stopping().is_cancelled());
        lifetime.stop_application();
    });

    host.run().await.unwrap();
}

struct HangingStartService;

impl HostedService for HangingStartService {
    fn start(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            std::future::pending::<()>().await;
            Ok(())
        })
    }

    fn stop(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move { Ok(()) })
    }
}

#[tokio::test]
async fn host_start_times_out_and_rolls_back_started_services() {
    let log = Arc::new(Mutex::new(Vec::new()));

    let mut builder = HostApplicationBuilder::new();
    builder.services.configure_options::<HostOptions, _>(|o| {
        o.startup_timeout = Some(Duration::from_millis(50));
        o.shutdown_timeout = Duration::from_millis(200);
    });
    let log1 = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "first",
            log: log1,
            fail_on_start: false,
        });
    builder
        .services
        .add_hosted_service_instance(HangingStartService);

    let mut host = builder.build().unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), host.start())
        .await
        .expect("start did not time out")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("start timed out")));
    assert_eq!(*log.lock().unwrap(), vec!["start:first", "stop:first"]);
}

struct HangingStopService;

impl HostedService for HangingStopService {
    fn start(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move { Ok(()) })
    }

    fn stop(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            std::future::pending::<()>().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn host_stop_times_out_when_service_ignores_cancellation() {
    let mut builder = HostApplicationBuilder::new();
    builder.services.configure_options::<HostOptions, _>(|o| {
        o.shutdown_timeout = Duration::from_millis(50);
    });
    builder
        .services
        .add_hosted_service_instance(HangingStopService);

    let mut host = builder.build().unwrap();
    host.start().await.unwrap();

    let err = tokio::time::timeout(Duration::from_secs(2), host.stop())
        .await
        .expect("stop did not time out")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("stop timed out")));
}

struct RecordingHangingStopService {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
}

impl HostedService for RecordingHangingStopService {
    fn start(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("start:{}", self.name));
            Ok(())
        })
    }

    fn stop(&self, _cancellation_token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("stop:{}", self.name));
            std::future::pending::<()>().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn host_stop_attempts_remaining_services_after_one_times_out() {
    let log = Arc::new(Mutex::new(Vec::new()));

    let mut builder = HostApplicationBuilder::new();
    builder.services.configure_options::<HostOptions, _>(|o| {
        o.shutdown_timeout = Duration::from_millis(50);
    });

    let first_log = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "first",
            log: first_log,
            fail_on_start: false,
        });
    let second_log = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHangingStopService {
            name: "second",
            log: second_log,
        });
    let third_log = Arc::clone(&log);
    builder
        .services
        .add_hosted_service_instance(RecordingHostedService {
            name: "third",
            log: third_log,
            fail_on_start: false,
        });

    let mut host = builder.build().unwrap();
    host.start().await.unwrap();

    let err = tokio::time::timeout(Duration::from_secs(2), host.stop())
        .await
        .expect("stop did not return")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("stop timed out")));
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "start:first",
            "start:second",
            "start:third",
            "stop:third",
            "stop:second",
            "stop:first",
        ]
    );
}

struct HangingDisposable;

impl AsyncDispose for HangingDisposable {
    fn dispose(&self) -> DisposeFuture<'_> {
        Box::pin(async move {
            std::future::pending::<()>().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn host_dispose_times_out_via_shutdown_timeout() {
    let mut builder = HostApplicationBuilder::new();
    builder.services.configure_options::<HostOptions, _>(|o| {
        o.shutdown_timeout = Duration::from_millis(50);
    });
    builder
        .services
        .add_singleton_disposable(|_| Ok(HangingDisposable));

    let mut host = builder.build().unwrap();
    let _ = host.services().get::<HangingDisposable>().unwrap();
    host.start().await.unwrap();

    let err = tokio::time::timeout(Duration::from_secs(2), host.stop())
        .await
        .expect("dispose did not time out")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("dispose timed out")));
}

struct FlakyWorker {
    attempts: Arc<AtomicUsize>,
    succeed_on: usize,
    lifetime: HostApplicationLifetime,
}

impl BackgroundService for FlakyWorker {
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture {
        let attempts = Arc::clone(&self.attempts);
        let succeed_on = self.succeed_on;
        let lifetime = self.lifetime.clone();
        Box::pin(async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt < succeed_on {
                return Err(DiError::Host(format!("attempt {attempt} failed")));
            }
            lifetime.stop_application();
            stopping_token.cancelled().await;
            Ok(())
        })
    }
}

struct AlwaysFailingWorker {
    attempts: Arc<AtomicUsize>,
}

impl BackgroundService for AlwaysFailingWorker {
    fn execute(&self, _stopping_token: CancellationToken) -> BackgroundFuture {
        let attempts = Arc::clone(&self.attempts);
        Box::pin(async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            Err(DiError::Host(format!("attempt {attempt} failed")))
        })
    }
}

struct CompletingWorker;

impl BackgroundService for CompletingWorker {
    fn execute(&self, _stopping_token: CancellationToken) -> BackgroundFuture {
        Box::pin(async { Ok(()) })
    }
}

struct PanicThenStopWorker {
    attempts: Arc<AtomicUsize>,
    lifetime: HostApplicationLifetime,
}

impl BackgroundService for PanicThenStopWorker {
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture {
        let attempts = Arc::clone(&self.attempts);
        let lifetime = self.lifetime.clone();
        Box::pin(async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt == 1 {
                panic!("background worker panicked once");
            }
            lifetime.stop_application();
            stopping_token.cancelled().await;
            Ok(())
        })
    }
}

fn fast_restart_options(max_restarts: Option<usize>) -> BackgroundServiceOptions {
    let mut options = BackgroundServiceOptions::default();
    options.on_error = BackgroundServiceExceptionBehavior::Ignore;
    options.restart = RestartPolicy::OnFailure;
    options.backoff.initial = Duration::from_millis(1);
    options.backoff.max = Duration::from_millis(2);
    options.backoff.multiplier = 1.0;
    options.backoff.jitter = false;
    options.backoff.max_restarts = max_restarts;
    options.backoff.reset_after = None;
    options
}

#[tokio::test]
async fn background_service_restarts_after_failure() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder.services.add_background_service_with_options(
        fast_restart_options(Some(5)),
        move |ctx| {
            Ok(FlakyWorker {
                attempts: Arc::clone(&worker_attempts),
                succeed_on: 3,
                lifetime: (*ctx.get::<HostApplicationLifetime>()?).clone(),
            })
        },
    );

    let mut host = builder.build().unwrap();
    tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn background_service_panic_restarts_on_failure() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder.services.add_background_service_with_options(
        fast_restart_options(Some(5)),
        move |ctx| {
            Ok(PanicThenStopWorker {
                attempts: Arc::clone(&worker_attempts),
                lifetime: (*ctx.get::<HostApplicationLifetime>()?).clone(),
            })
        },
    );

    let mut host = builder.build().unwrap();
    tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn background_service_stop_host_on_completion_takes_priority_over_restart() {
    let mut options = BackgroundServiceOptions::default();
    options.stop_host_on_completion = true;
    options.restart = RestartPolicy::Always;

    let mut builder = HostApplicationBuilder::new();
    builder
        .services
        .add_background_service_with_options(options, |_| Ok(CompletingWorker));

    let mut host = builder.build().unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("completed before shutdown")));
}

#[tokio::test]
async fn background_service_always_restarts_after_completion() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut options = fast_restart_options(Some(5));
    options.restart = RestartPolicy::Always;

    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder
        .services
        .add_background_service_with_options(options, move |ctx| {
            Ok(FlakyWorker {
                attempts: Arc::clone(&worker_attempts),
                succeed_on: 3,
                lifetime: (*ctx.get::<HostApplicationLifetime>()?).clone(),
            })
        });

    let mut host = builder.build().unwrap();
    tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn background_service_exhaustion_stops_host() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut options = fast_restart_options(Some(1));
    options.on_exhausted = RestartExhaustedBehavior::StopHost;

    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder
        .services
        .add_background_service_with_options(options, move |_| {
            Ok(AlwaysFailingWorker {
                attempts: Arc::clone(&worker_attempts),
            })
        });

    let mut host = builder.build().unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap_err();
    assert!(matches!(err, DiError::Host(msg) if msg.contains("restart budget")));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn background_service_exhaustion_can_log_and_continue() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut options = fast_restart_options(Some(1));
    options.on_exhausted = RestartExhaustedBehavior::LogOnly;

    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder
        .services
        .add_background_service_with_options(options, move |_| {
            Ok(AlwaysFailingWorker {
                attempts: Arc::clone(&worker_attempts),
            })
        });

    let mut host = builder.build().unwrap();
    let lifetime = host.lifetime().clone();
    let wait_attempts = Arc::clone(&attempts);
    tokio::spawn(async move {
        while wait_attempts.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        lifetime.stop_application();
    });

    tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn background_service_backoff_is_cancelled_by_stop() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut options = fast_restart_options(None);
    options.backoff.initial = Duration::from_secs(10);
    options.backoff.max = Duration::from_secs(10);

    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder
        .services
        .add_background_service_with_options(options, move |_| {
            Ok(AlwaysFailingWorker {
                attempts: Arc::clone(&worker_attempts),
            })
        });

    let mut host = builder.build().unwrap();
    host.start().await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while attempts.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("worker never ran");
    tokio::time::timeout(Duration::from_secs(1), host.stop())
        .await
        .expect("stop waited for restart backoff")
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn builder_rejects_stop_host_with_on_failure_restart() {
    let mut options = BackgroundServiceOptions::default();
    options.restart = RestartPolicy::OnFailure;

    let mut builder = HostApplicationBuilder::new();
    builder
        .services
        .add_background_service_with_options(options, |_| Ok(FailingWorker));

    let err = match builder.build() {
        Ok(_) => panic!("contradictory background service options were accepted"),
        Err(err) => err,
    };
    assert!(matches!(err, DiError::Host(msg) if msg.contains("RestartPolicy::OnFailure")));
}

struct SlowFlakyWorker {
    attempts: Arc<AtomicUsize>,
    fail_until: usize,
    lifetime: HostApplicationLifetime,
}

impl BackgroundService for SlowFlakyWorker {
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture {
        let attempts = Arc::clone(&self.attempts);
        let fail_until = self.fail_until;
        let lifetime = self.lifetime.clone();
        Box::pin(async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt <= fail_until {
                tokio::time::sleep(Duration::from_millis(20)).await;
                return Err(DiError::Host(format!("attempt {attempt} failed")));
            }
            lifetime.stop_application();
            stopping_token.cancelled().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn background_service_reset_after_restores_restart_budget() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut options = fast_restart_options(Some(1));
    options.backoff.reset_after = Some(Duration::from_millis(10));

    let mut builder = HostApplicationBuilder::new();
    let worker_attempts = Arc::clone(&attempts);
    builder
        .services
        .add_background_service_with_options(options, move |ctx| {
            Ok(SlowFlakyWorker {
                attempts: Arc::clone(&worker_attempts),
                fail_until: 2,
                lifetime: (*ctx.get::<HostApplicationLifetime>()?).clone(),
            })
        });

    let mut host = builder.build().unwrap();
    tokio::time::timeout(Duration::from_secs(2), host.run())
        .await
        .expect("host did not stop")
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

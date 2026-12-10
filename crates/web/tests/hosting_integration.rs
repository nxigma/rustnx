use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use http::StatusCode;
use rustnx_hosting::{
    AsyncDispose, BackgroundFuture, BackgroundService, CancellationToken, DiError, DisposeFuture,
    HostApplicationBuilderSettings, HostFuture, HostServiceCollectionExt, HostedService, Options,
    OptionsServiceCollectionExt,
};
use rustnx_web::{FromServices, Results, WebApplication, WebError};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct GreetingOptions {
    message: String,
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("rustnx_web_test_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn web_application_integrates_configuration_environment_and_options() {
    let dir = TempDir::new();
    std::fs::write(
        dir.path().join("appsettings.json"),
        r#"{"Greeting": {"message": "hello from base"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("appsettings.Development.json"),
        r#"{"Greeting": {"message": "hello from dev"}}"#,
    )
    .unwrap();

    let mut builder = WebApplication::builder_with_settings({
        let mut settings = HostApplicationBuilderSettings::default();
        settings.args = vec!["--Greeting:message=hello from cli".to_string()];
        settings.environment_name = Some("Development".to_string());
        settings.content_root_path = Some(dir.path().to_path_buf());
        settings
    });

    assert!(builder.environment().is_development());
    assert_eq!(
        builder
            .configuration()
            .get_string("Greeting:message")
            .as_deref(),
        Some("hello from cli")
    );

    builder
        .services()
        .add_options::<GreetingOptions>()
        .bind_configuration("Greeting")
        .validate_on_start();

    let mut app = builder.try_build().unwrap();
    assert!(app.environment().is_development());

    app.map_get(
        "/greet",
        |FromServices(opts): FromServices<Options<GreetingOptions>>| async move {
            Results::text(StatusCode::OK, opts.message.clone())
        },
    )
    .unwrap();

    let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
    let port = server.listening_port();
    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let handle = tokio::spawn(async move { server.run_with_shutdown(server_shutdown).await });

    let body = reqwest_get_text(port, "/greet").await;
    assert_eq!(body, "hello from cli");

    shutdown.cancel();
    handle.await.unwrap().unwrap();
}

struct RecordingService {
    log: Arc<Mutex<Vec<String>>>,
}

impl HostedService for RecordingService {
    fn start(&self, _ct: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push("hosted:start".to_string());
            Ok(())
        })
    }

    fn stop(&self, _ct: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push("hosted:stop".to_string());
            Ok(())
        })
    }
}

struct DisposableMarker {
    log: Arc<Mutex<Vec<String>>>,
}

impl AsyncDispose for DisposableMarker {
    fn dispose(&self) -> DisposeFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push("di:dispose".to_string());
            Ok(())
        })
    }
}

#[tokio::test]
async fn web_server_runs_hosted_services_and_disposes_on_shutdown() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut builder = WebApplication::builder();

    let log_svc = Arc::clone(&log);
    builder
        .services()
        .add_hosted_service_instance(RecordingService { log: log_svc });

    let log_disp = Arc::clone(&log);
    builder.services().add_singleton_disposable(move |_| {
        Ok(DisposableMarker {
            log: Arc::clone(&log_disp),
        })
    });

    let mut app = builder.build();
    let _ = app.services().get::<DisposableMarker>().unwrap();
    app.map_get("/ping", || async { Results::text(StatusCode::OK, "pong") })
        .unwrap();

    let lifetime = app.lifetime().clone();
    let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
    let port = server.listening_port();
    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let handle = tokio::spawn(async move { server.run_with_shutdown(server_shutdown).await });

    let body = reqwest_get_text(port, "/ping").await;
    assert_eq!(body, "pong");
    assert!(lifetime.application_started().is_cancelled());

    shutdown.cancel();
    handle.await.unwrap().unwrap();
    assert!(lifetime.application_stopped().is_cancelled());

    assert_eq!(
        *log.lock().unwrap(),
        vec!["hosted:start", "hosted:stop", "di:dispose"]
    );
}

struct CrashingBackgroundWorker;

impl BackgroundService for CrashingBackgroundWorker {
    fn execute(&self, _stopping_token: CancellationToken) -> BackgroundFuture {
        Box::pin(async move { Err(DiError::Host("fatal worker failure".to_string())) })
    }
}

#[tokio::test]
async fn web_server_stops_and_returns_error_when_background_service_fails() {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_background_service(|_| Ok(CrashingBackgroundWorker));

    let app = builder.build();
    let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
    let err = server.run().await.unwrap_err();
    assert!(
        matches!(err, WebError::Service(DiError::Host(msg)) if msg.contains("fatal worker failure"))
    );
}

async fn reqwest_get_text(port: u16, path: &str) -> String {
    let path = path.to_string();
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        use std::net::TcpStream;

        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).unwrap();

        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        raw.split_once("\r\n\r\n")
            .map(|(_, body)| body.to_string())
            .unwrap_or_default()
    })
    .await
    .unwrap()
}

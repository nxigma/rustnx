//! L-02 regression: `WebServer::run` must shut down gracefully on `SIGTERM` (what Docker,
//! Kubernetes and systemd send), not only on Ctrl+C. Lives in its own test binary because it
//! signals the whole process.
#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::StatusCode;
use rustnx_hosting::{CancellationToken, HostFuture, HostServiceCollectionExt, HostedService};
use rustnx_web::{Results, WebApplication};

struct RecordingService {
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl HostedService for RecordingService {
    fn start(&self, _token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push("start");
            Ok(())
        })
    }

    fn stop(&self, _token: CancellationToken) -> HostFuture<'_> {
        Box::pin(async move {
            self.log.lock().unwrap().push("stop");
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_triggers_graceful_shutdown_of_web_server() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_hosted_service_instance(RecordingService {
            log: Arc::clone(&log),
        });

    let mut app = builder.build();
    app.map_get("/", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();
    let lifetime = app.lifetime().clone();

    let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
    let handle = tokio::spawn(server.run());

    // The signal handlers are registered before the host starts, so once the application has
    // started a SIGTERM is guaranteed to be observed (and not kill the test process).
    tokio::time::timeout(
        Duration::from_secs(5),
        lifetime.application_started().cancelled(),
    )
    .await
    .expect("server did not start");

    // SAFETY: sending a signal to our own process has no memory-safety implications.
    let rc = unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
    assert_eq!(rc, 0);

    let result = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server did not shut down after SIGTERM")
        .unwrap();
    result.unwrap();

    assert!(lifetime.application_stopped().is_cancelled());
    assert_eq!(*log.lock().unwrap(), vec!["start", "stop"]);
}

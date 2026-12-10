//! `HttpServerOptions::per_core_workers`: connections are served by dedicated threads, each
//! with its own runtime and `SO_REUSEPORT` listener.
#![cfg(unix)]

use std::collections::HashSet;
use std::time::Duration;

use http::StatusCode;
use rustnx_web::{CancellationToken, Results, WebApplication};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn app(workers: usize) -> WebApplication {
    let mut builder = WebApplication::builder();
    builder.configure_server(|options| options.per_core_workers = Some(workers));
    let mut app = builder.build();
    app.map_get("/thread", || async {
        let name = std::thread::current()
            .name()
            .unwrap_or_default()
            .to_string();
        Results::text(StatusCode::OK, name)
    })
    .unwrap();
    app
}

async fn get(port: u16, path: &str) -> (String, String) {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text.lines().next().unwrap_or_default().to_string();
    let body = text
        .split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    (status, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serves_requests_on_worker_threads_and_shuts_down() {
    let server = app(3).bind(([127, 0, 0, 1], 0)).await.unwrap();
    let port = server.listening_port();
    let shutdown = CancellationToken::new();
    let handle = tokio::spawn(server.run_with_shutdown(shutdown.clone()));

    let mut threads = HashSet::new();
    let requests: Vec<_> = (0..64)
        .map(|_| tokio::spawn(get(port, "/thread")))
        .collect();
    for request in requests {
        let (status, body) = request.await.unwrap();
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(body.starts_with("rustnx-http-"), "served on {body:?}");
        threads.insert(body);
    }
    assert!(threads.len() <= 3, "more threads than workers: {threads:?}");

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server did not shut down")
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_closes_idle_keep_alive_connections() {
    let server = app(2).bind(([127, 0, 0, 1], 0)).await.unwrap();
    let port = server.listening_port();
    let shutdown = CancellationToken::new();
    let handle = tokio::spawn(server.run_with_shutdown(shutdown.clone()));

    // A kept-alive connection must not hold the worker open past graceful shutdown.
    let mut idle = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    idle.write_all(b"GET /thread HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 256];
    let read = idle.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..read]).starts_with("HTTP/1.1 200 OK"));

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server did not shut down")
        .unwrap()
        .unwrap();
}

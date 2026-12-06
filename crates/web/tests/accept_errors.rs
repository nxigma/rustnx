//! H-02 regression: a resource error from `accept()` (here `EMFILE`, file descriptors
//! exhausted) must not terminate the server. Lives in its own test binary because it lowers
//! the process-wide `RLIMIT_NOFILE`.
#![cfg(target_os = "linux")]

use std::time::Duration;

use http::StatusCode;
use rustnx_web::{CancellationToken, Results, WebApplication};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn open_fd_count() -> u64 {
    std::fs::read_dir("/proc/self/fd").unwrap().count() as u64
}

fn nofile_limit() -> libc::rlimit {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid, writable rlimit.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    limit
}

fn set_nofile_limit(limit: &libc::rlimit) {
    // SAFETY: `limit` is a valid rlimit; lowering/restoring the soft limit is always allowed
    // up to the hard limit.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) }, 0);
}

async fn get_status_line(port: u16) -> String {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    String::from_utf8_lossy(&raw)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_keeps_running_when_accept_hits_emfile() {
    let mut app = WebApplication::builder().build();
    app.map_get("/", || async { Results::text(StatusCode::OK, "ok") })
        .unwrap();

    let server = app.bind(([127, 0, 0, 1], 0)).await.unwrap();
    let port = server.listening_port();
    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    let handle = tokio::spawn(async move { server.run_with_shutdown(token).await });

    // Warm up so every lazily created runtime resource exists before the limit is lowered.
    assert_eq!(get_status_line(port).await, "HTTP/1.1 200 OK");

    let original = nofile_limit();
    let exhausted = libc::rlimit {
        rlim_cur: open_fd_count() + 6,
        rlim_max: original.rlim_max,
    };
    set_nofile_limit(&exhausted);

    // Each client connection costs one fd here, and one more once the server accepts it.
    // Keep connecting until the client side fails: by then the server has had a pending
    // connection it could not accept (EMFILE).
    let mut clients = Vec::new();
    for _ in 0..64 {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => clients.push(stream),
            Err(_) => break,
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    let died_while_exhausted = handle.is_finished();

    drop(clients);
    set_nofile_limit(&original);

    assert!(
        !died_while_exhausted,
        "server stopped after accept() failed: {:?}",
        handle.await
    );

    let status = tokio::time::timeout(Duration::from_secs(5), get_status_line(port))
        .await
        .expect("server stopped serving after fd exhaustion");
    assert_eq!(status, "HTTP/1.1 200 OK");

    shutdown.cancel();
    handle.await.unwrap().unwrap();
}

# Responses

`Results` provides concise response builders returning either `WebResponse` or `WebResult<WebResponse>` (both of which implement `IntoResponse`).

## `Results` Helpers

| Helper | Status & Headers |
|---|---|
| `Results::ok()` | `200 OK` with empty body |
| `Results::no_content()` | `204 No Content` with empty body |
| `Results::not_modified()` | `304 Not Modified` with empty body |
| `Results::status(code)` | Given `StatusCode` with empty body |
| `Results::text(code, body)` | `text/plain; charset=utf-8` |
| `Results::html(code, body)` | `text/html; charset=utf-8` |
| `Results::bytes(code, body, content_type)` | Buffered bytes with an explicit `Content-Type` |
| `Results::stream(stream, code, content_type)` | Streams async `Stream<Item = Result<Bytes, E>>` frames |
| `Results::stream_with_headers(stream, code, content_type, headers)` | Streams frames and merges additional headers (for example `Cache-Control`) |
| `Results::sse(stream)` | Streams any `Stream<Item = T>` as `text/event-stream`; `T: IntoSseEvent` |
| `Results::sse_from_broadcast(receiver)` | SSE from `tokio::sync::broadcast::Receiver<T>`; lagged messages are skipped |
| `Results::sse_from_mpsc(receiver)` | SSE from `tokio::sync::mpsc::Receiver<T>` |
| `Results::json(code, &value)` | `application/json; charset=utf-8` |
| `Results::created(location, &value)` | `201 Created` + `Location` header + JSON payload |
| `Results::not_found(detail)` | `404 Not Found` Problem Details |
| `Results::bad_request(detail)` | `400 Bad Request` Problem Details |
| `Results::problem(code, title, detail)` | RFC 9457 `application/problem+json; charset=utf-8` |
| `Results::problem_details(problem)` | Serializes a structured `ProblemDetails` with custom extensions |
| `Results::validation_problem(errors, title, status)` | `400` RFC 9457 validation problem with `errors` dictionary |

`Json(value)` and `StatusCode` also implement `IntoResponse` directly.

## Streaming, SSE, and Shutdown

Long-lived responses should stop when the request's cancellation token is cancelled. Extract
`CancellationToken` in the handler or read `RequestContext::cancellation_token()`, and use it to
end the stream. The token is cancelled on request timeout and server shutdown. A stream that ignores
it can keep graceful drain waiting until `shutdown_drain_timeout` expires.

For SSE, prefer the dedicated helpers. They set `text/event-stream; charset=utf-8`,
`Cache-Control: no-cache`, and `X-Accel-Buffering: no`. Use `Results::sse` for any
`Stream<Item = T>` where `T: IntoSseEvent`; use `Results::sse_from_broadcast` or
`Results::sse_from_mpsc` for Tokio channels (those source types get dedicated constructors because
Rust coherence prevents overlapping the blanket `Stream` implementation with concrete receivers).

```rust
use std::time::Duration;
use rustnx::web::{FromServices, RequestContext, Results};

app.map_get(
    "/events",
    |context: RequestContext, FromServices(hub): FromServices<EventHub>| async move {
        Results::sse_from_broadcast(hub.subscribe())
            .with_event_name("log")
            .with_keep_alive(Duration::from_secs(15))
            .with_cancellation(context.cancellation_token().clone())
    },
)?;
```

`SseEvent` supports text, JSON, comments, event names, IDs, and retry delays. Chain
`.with_cancellation(token)` to end the response automatically on request timeout or server
shutdown. Without it, the source stream must stop itself when the request is cancelled; select on
the `CancellationToken` when the source would otherwise stay open.

## Structured `ProblemDetails`

`ProblemDetails` implements RFC 9457 (`type`, `title`, `status`, optional `detail` and `instance`, plus top-level flattened extension fields) and `IntoResponse`:

```rust
use rustnx::web::StatusCode;
use rustnx::web::ProblemDetails;

app.map_get("/conflict", || async {
    ProblemDetails::new(StatusCode::CONFLICT, "Warehouse already exists")
        .with_type("https://nxigma.dev/problems/warehouse-conflict")
        .with_detail("Warehouse code WH-01 is already registered.")
        .with_extension("code", "WAREHOUSE_EXISTS")
})?;
```

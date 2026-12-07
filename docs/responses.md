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
| `Results::stream(stream, code, content_type)` | Streams async `Stream<Item = Result<Bytes, E>>` frames |
| `Results::json(code, &value)` | `application/json; charset=utf-8` |
| `Results::created(location, &value)` | `201 Created` + `Location` header + JSON payload |
| `Results::not_found(detail)` | `404 Not Found` Problem Details |
| `Results::bad_request(detail)` | `400 Bad Request` Problem Details |
| `Results::problem(code, title, detail)` | RFC 9457 `application/problem+json; charset=utf-8` |
| `Results::problem_details(problem)` | Serializes a structured `ProblemDetails` with custom extensions |
| `Results::validation_problem(errors, title, status)` | `400` RFC 9457 validation problem with `errors` dictionary |

`Json(value)` and `StatusCode` also implement `IntoResponse` directly.

## Structured `ProblemDetails`

`ProblemDetails` implements RFC 9457 (`type`, `title`, `status`, optional `detail` and `instance`, plus top-level flattened extension fields) and `IntoResponse`:

```rust
use http::StatusCode;
use rustnx::web::ProblemDetails;

app.map_get("/conflict", || async {
    ProblemDetails::new(StatusCode::CONFLICT, "Warehouse already exists")
        .with_type("https://nxigma.dev/problems/warehouse-conflict")
        .with_detail("Warehouse code WH-01 is already registered.")
        .with_extension("code", "WAREHOUSE_EXISTS")
})?;
```

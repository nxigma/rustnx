#![doc = include_str!("../README.md")]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use rustnx_hosting::{CancellationToken, LoggingServiceCollectionExt, ServiceCollection};
use rustnx_web::{
    IntoResponse, IntoSseEvent, Next, RequestContext, Results, RouteHandlerBuilder, SseEvent,
    WebApplication, WebError, WebResult,
};
use serde::Serialize;
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Instrument, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context as LayerContext;
use tracing_subscriber::registry::LookupSpan;

const DEFAULT_HISTOGRAM_BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

static FALLBACK_ID_SEQ: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
    static CURRENT_TRACE_CONTEXT: TraceContext;
}

/// Returns the [`TraceContext`] of the current request graph, when telemetry
/// middleware is active on this task.
pub fn current_trace_context() -> Option<TraceContext> {
    CURRENT_TRACE_CONTEXT.try_with(TraceContext::clone).ok()
}

/// Runs `future` with `context` as the active [`TraceContext`]. Useful for
/// background work that starts a new trace or continues a detached one.
pub async fn with_trace_context<F>(context: TraceContext, future: F) -> F::Output
where
    F: std::future::Future,
{
    CURRENT_TRACE_CONTEXT.scope(context, future).await
}

/// Configuration options for RustNX telemetry.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TelemetryOptions {
    pub service_name: String,
    pub service_version: String,
    pub ring_buffer_capacity: usize,
    pub stream_capacity: usize,
}

impl Default for TelemetryOptions {
    fn default() -> Self {
        Self {
            service_name: "rustnx-service".to_string(),
            service_version: env!("CARGO_PKG_VERSION").to_string(),
            ring_buffer_capacity: 512,
            stream_capacity: 256,
        }
    }
}

/// Parsed W3C `traceparent` header (`00-<32-hex-trace-id>-<16-hex-span-id>-<2-hex-flags>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceParent {
    pub version: String,
    pub trace_id: String,
    pub parent_span_id: String,
    pub trace_flags: String,
}

/// Per-request trace context stored in [`RequestContext`] items by `use_telemetry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub trace_flags: String,
}

impl TraceContext {
    /// Starts a new trace rooted at the current component.
    pub fn root() -> Self {
        Self {
            trace_id: generate_trace_id(),
            span_id: generate_span_id(),
            parent_span_id: None,
            trace_flags: "01".to_string(),
        }
    }

    /// Creates a child context with a fresh span id, keeping the trace id.
    pub fn child(&self) -> Self {
        Self {
            trace_id: self.trace_id.clone(),
            span_id: generate_span_id(),
            parent_span_id: Some(self.span_id.clone()),
            trace_flags: normalize_trace_flags(&self.trace_flags),
        }
    }

    /// Formats this context as a W3C `traceparent` header value.
    pub fn to_traceparent(&self) -> String {
        format!(
            "00-{}-{}-{}",
            self.trace_id,
            self.span_id,
            normalize_trace_flags(&self.trace_flags)
        )
    }
}

/// Parses a W3C `traceparent` header value.
pub fn parse_traceparent(raw: &str) -> Option<TraceParent> {
    let raw = raw.trim();
    let mut parts = raw.split('-');
    let version = parts.next()?;
    let trace_id = parts.next()?;
    let parent_id = parts.next()?;
    let trace_flags = parts.next()?;

    if version.len() != 2 || !version.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let version = version.to_ascii_lowercase();
    if version == "ff" || (version == "00" && parts.next().is_some()) {
        return None;
    }
    if !is_nonzero_hex(trace_id, 32) || !is_nonzero_hex(parent_id, 16) {
        return None;
    }
    if trace_flags.len() != 2 || !trace_flags.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    Some(TraceParent {
        version,
        trace_id: trace_id.to_ascii_lowercase(),
        parent_span_id: parent_id.to_ascii_lowercase(),
        trace_flags: trace_flags.to_ascii_lowercase(),
    })
}

fn is_nonzero_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && value.bytes().any(|b| b != b'0')
}

fn generate_trace_id() -> String {
    generate_random_hex::<16>()
}

fn generate_span_id() -> String {
    generate_random_hex::<8>()
}

const RNG_BUFFER_BYTES: usize = 256;

thread_local! {
    static RNG_BUFFER: RefCell<([u8; RNG_BUFFER_BYTES], usize)> =
        const { RefCell::new(([0u8; RNG_BUFFER_BYTES], RNG_BUFFER_BYTES)) };
}

fn fill_random(bytes: &mut [u8]) -> bool {
    if bytes.len() > RNG_BUFFER_BYTES {
        return getrandom::getrandom(bytes).is_ok();
    }
    RNG_BUFFER.with(|buffer| {
        let mut buffer = buffer.borrow_mut();
        let (pool, offset) = &mut *buffer;
        if *offset + bytes.len() > RNG_BUFFER_BYTES {
            if getrandom::getrandom(pool).is_err() {
                return false;
            }
            *offset = 0;
        }
        bytes.copy_from_slice(&pool[*offset..*offset + bytes.len()]);
        *offset += bytes.len();
        true
    })
}

fn generate_random_hex<const N: usize>() -> String {
    let mut bytes = [0u8; N];
    if !fill_random(&mut bytes) {
        let seq = FALLBACK_ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let mut state = nanos ^ seq.rotate_left(32);
        for byte in &mut bytes {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
    }
    if bytes.iter().all(|&byte| byte == 0) {
        bytes[N - 1] = 1;
    }
    encode_hex(&bytes)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn normalize_trace_flags(raw: &str) -> String {
    match u8::from_str_radix(raw, 16) {
        Ok(flags) if flags & 0x01 != 0 => "01".to_string(),
        _ => "00".to_string(),
    }
}

/// A finished span captured by [`TelemetryLayer`] for Studio waterfall inspection.
#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySpan {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub target: String,
    pub level: String,
    pub start_unix_ms: u64,
    pub duration_ms: f64,
    pub attributes: BTreeMap<String, String>,
}

impl IntoSseEvent for TelemetrySpan {
    fn into_sse_event(self) -> WebResult<SseEvent> {
        SseEvent::json(&self)
    }
}

#[derive(Debug, Serialize)]
struct TelemetrySnapshot<'a> {
    service_name: &'a str,
    service_version: &'a str,
    spans: Vec<TelemetrySpan>,
}

/// Bounded ring buffer and live broadcast hub for captured spans.
#[derive(Clone)]
pub struct TelemetryStore {
    options: TelemetryOptions,
    buffer: Arc<Mutex<VecDeque<TelemetrySpan>>>,
    sender: broadcast::Sender<TelemetrySpan>,
}

impl TelemetryStore {
    pub fn new(options: TelemetryOptions) -> Self {
        let capacity = options.stream_capacity.max(16);
        let buf_capacity = options.ring_buffer_capacity.max(16);
        let (sender, _) = broadcast::channel(capacity);
        Self {
            options,
            buffer: Arc::new(Mutex::new(VecDeque::with_capacity(buf_capacity))),
            sender,
        }
    }

    pub fn options(&self) -> &TelemetryOptions {
        &self.options
    }

    /// Records a finished span into the ring buffer and broadcasts it to live subscribers.
    pub fn record_span(&self, span: TelemetrySpan) {
        let cap = self.options.ring_buffer_capacity.max(1);
        {
            let mut buffer = self
                .buffer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if buffer.len() >= cap {
                buffer.pop_front();
            }
            buffer.push_back(span.clone());
        }
        let _ = self.sender.send(span);
    }

    /// Returns a snapshot of all spans currently in the ring buffer.
    pub fn snapshot(&self) -> Vec<TelemetrySpan> {
        self.buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Subscribes to live [`TelemetrySpan`] events.
    pub fn subscribe(&self) -> broadcast::Receiver<TelemetrySpan> {
        self.sender.subscribe()
    }

    /// Creates a [`TelemetryLayer`] that feeds finished `tracing` spans into this store.
    pub fn layer(&self) -> TelemetryLayer {
        TelemetryLayer {
            store: self.clone(),
        }
    }
}

struct SpanTiming {
    start: Instant,
    start_unix_ms: u64,
    span_id: String,
    trace_id: Option<String>,
    parent_span_id: Option<String>,
    attributes: BTreeMap<String, String>,
}

#[derive(Default)]
struct FieldRecorder {
    fields: BTreeMap<String, String>,
}

impl Visit for FieldRecorder {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields
            .insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields
            .insert(field.name().to_string(), format!("{value:?}"));
    }
}

/// [`tracing_subscriber::Layer`] that captures spans into a [`TelemetryStore`].
#[derive(Clone)]
pub struct TelemetryLayer {
    store: TelemetryStore,
}

impl<S> Layer<S> for TelemetryLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: LayerContext<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else {
            return;
        };

        let mut recorder = FieldRecorder::default();
        attrs.record(&mut recorder);

        let trace_id = recorder.fields.get("trace_id").cloned();
        let explicit_span_id = recorder.fields.get("span_id").cloned();
        let explicit_parent = recorder.fields.get("parent_span_id").cloned();

        let (inherited_trace_id, parent_span_id) = match span.parent() {
            Some(parent) => {
                let exts = parent.extensions();
                match exts.get::<SpanTiming>() {
                    Some(timing) => (
                        timing.trace_id.clone(),
                        explicit_parent.or_else(|| Some(timing.span_id.clone())),
                    ),
                    None => (None, explicit_parent),
                }
            }
            None => (None, explicit_parent),
        };

        let start_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        span.extensions_mut().insert(SpanTiming {
            start: Instant::now(),
            start_unix_ms,
            span_id: explicit_span_id.unwrap_or_else(generate_span_id),
            trace_id: trace_id.or(inherited_trace_id),
            parent_span_id,
            attributes: recorder.fields,
        });
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        ctx: LayerContext<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut recorder = FieldRecorder::default();
        values.record(&mut recorder);
        if let Some(timing) = span.extensions_mut().get_mut::<SpanTiming>() {
            for (k, v) in recorder.fields {
                if k == "trace_id" {
                    timing.trace_id = Some(v.clone());
                }
                timing.attributes.insert(k, v);
            }
        }
    }

    fn on_close(&self, id: tracing::span::Id, ctx: LayerContext<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let meta = span.metadata();
        let mut exts = span.extensions_mut();
        let Some(timing) = exts.remove::<SpanTiming>() else {
            return;
        };

        let duration_ms = timing.start.elapsed().as_secs_f64() * 1000.0;
        let trace_id = timing.trace_id.unwrap_or_else(|| "untraced".to_string());

        self.store.record_span(TelemetrySpan {
            trace_id,
            span_id: timing.span_id,
            parent_span_id: timing.parent_span_id,
            name: meta.name().to_string(),
            target: meta.target().to_string(),
            level: meta.level().to_string(),
            start_unix_ms: timing.start_unix_ms,
            duration_ms,
            attributes: timing.attributes,
        });
    }
}

#[derive(Default)]
struct HistogramState {
    buckets: Vec<(f64, u64)>,
    sum: f64,
    count: u64,
}

impl HistogramState {
    fn new() -> Self {
        Self {
            buckets: DEFAULT_HISTOGRAM_BUCKETS.iter().map(|&b| (b, 0)).collect(),
            sum: 0.0,
            count: 0,
        }
    }

    fn observe(&mut self, value: f64) {
        for (bound, count) in &mut self.buckets {
            if value <= *bound {
                *count += 1;
            }
        }
        self.sum += value;
        self.count += 1;
    }
}

#[derive(Default)]
struct MetricsInner {
    in_flight: i64,
    http_requests_total: BTreeMap<(String, u16), u64>,
    http_duration: Option<HistogramState>,
    custom_counters: BTreeMap<String, (String, BTreeMap<String, u64>)>,
    custom_gauges: BTreeMap<String, (String, BTreeMap<String, f64>)>,
    custom_histograms: BTreeMap<String, (String, HistogramState)>,
}

/// Thread-safe Prometheus metrics registry.
#[derive(Clone, Default)]
pub struct MetricsRegistry {
    inner: Arc<Mutex<MetricsInner>>,
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn inc_in_flight(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.in_flight += 1;
    }

    pub fn dec_in_flight(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.in_flight = (inner.in_flight - 1).max(0);
    }

    pub fn record_http_request(&self, method: &str, status: u16, duration_secs: f64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *inner
            .http_requests_total
            .entry((method.to_string(), status))
            .or_insert(0) += 1;
        inner
            .http_duration
            .get_or_insert_with(HistogramState::new)
            .observe(duration_secs);
    }

    /// Increments a named counter with optional Prometheus `labels` (already formatted like `key="val"`).
    pub fn increment_counter(&self, name: &str, help: &str, labels: &[(&str, &str)], delta: u64) {
        let key = format_labels(labels);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = inner
            .custom_counters
            .entry(name.to_string())
            .or_insert_with(|| (help.to_string(), BTreeMap::new()));
        *entry.1.entry(key).or_insert(0) += delta;
    }

    /// Sets a named gauge value.
    pub fn set_gauge(&self, name: &str, help: &str, labels: &[(&str, &str)], value: f64) {
        let key = format_labels(labels);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = inner
            .custom_gauges
            .entry(name.to_string())
            .or_insert_with(|| (help.to_string(), BTreeMap::new()));
        entry.1.insert(key, value);
    }

    /// Observes a value in a named histogram.
    pub fn observe_histogram(&self, name: &str, help: &str, value: f64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = inner
            .custom_histograms
            .entry(name.to_string())
            .or_insert_with(|| (help.to_string(), HistogramState::new()));
        entry.1.observe(value);
    }

    /// Renders all metrics in standard Prometheus text exposition format (`0.0.4`).
    pub fn render_prometheus(&self, options: &TelemetryOptions) -> String {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut out = String::new();
        let _ = writeln!(out, "# HELP service_info Static service metadata");
        let _ = writeln!(out, "# TYPE service_info gauge");
        let _ = writeln!(
            out,
            "service_info{{service_name=\"{}\",service_version=\"{}\"}} 1",
            escape_label(&options.service_name),
            escape_label(&options.service_version),
        );

        let _ = writeln!(
            out,
            "# HELP http_requests_in_flight Current in-flight HTTP requests"
        );
        let _ = writeln!(out, "# TYPE http_requests_in_flight gauge");
        let _ = writeln!(out, "http_requests_in_flight {}", inner.in_flight);

        if !inner.http_requests_total.is_empty() {
            let _ = writeln!(
                out,
                "# HELP http_requests_total Total HTTP requests handled"
            );
            let _ = writeln!(out, "# TYPE http_requests_total counter");
            for ((method, status), count) in &inner.http_requests_total {
                let _ = writeln!(
                    out,
                    "http_requests_total{{method=\"{}\",status=\"{}\"}} {}",
                    escape_label(method),
                    status,
                    count
                );
            }
        }

        if let Some(hist) = &inner.http_duration {
            render_histogram(
                &mut out,
                "http_request_duration_seconds",
                "HTTP request latency in seconds",
                hist,
            );
        }

        for (name, (help, values)) in &inner.custom_counters {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} counter");
            for (labels, value) in values {
                if labels.is_empty() {
                    let _ = writeln!(out, "{name} {value}");
                } else {
                    let _ = writeln!(out, "{name}{{{labels}}} {value}");
                }
            }
        }

        for (name, (help, values)) in &inner.custom_gauges {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} gauge");
            for (labels, value) in values {
                if labels.is_empty() {
                    let _ = writeln!(out, "{name} {value}");
                } else {
                    let _ = writeln!(out, "{name}{{{labels}}} {value}");
                }
            }
        }

        for (name, (help, hist)) in &inner.custom_histograms {
            render_histogram(&mut out, name, help, hist);
        }

        out
    }
}

fn render_histogram(out: &mut String, name: &str, help: &str, hist: &HistogramState) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for (bound, count) in &hist.buckets {
        let _ = writeln!(out, "{name}_bucket{{le=\"{bound}\"}} {count}");
    }
    let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {}", hist.count);
    let _ = writeln!(out, "{name}_sum {}", hist.sum);
    let _ = writeln!(out, "{name}_count {}", hist.count);
}

fn format_labels(labels: &[(&str, &str)]) -> String {
    labels
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", escape_label(v)))
        .collect::<Vec<_>>()
        .join(",")
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Extension methods on [`ServiceCollection`] for registering telemetry services.
pub trait TelemetryServiceCollectionExt {
    fn add_telemetry(&mut self, configure: impl FnOnce(&mut TelemetryOptions)) -> &mut Self;
}

impl TelemetryServiceCollectionExt for ServiceCollection {
    fn add_telemetry(&mut self, configure: impl FnOnce(&mut TelemetryOptions)) -> &mut Self {
        let mut options = TelemetryOptions::default();
        configure(&mut options);
        let store = TelemetryStore::new(options.clone());
        let metrics = MetricsRegistry::new();
        let layer_store = store.clone();
        self.add_instance(options);
        self.add_instance(store);
        self.add_instance(metrics);
        self.add_tracing_layer(move || Box::new(layer_store.layer()));
        self
    }
}

/// Extension methods on [`WebApplication`] for telemetry middleware and endpoints.
pub trait TelemetryWebApplicationExt {
    /// Enables automatic W3C `traceparent` propagation, `X-Trace-Id` response headers,
    /// HTTP span instrumentation, and Prometheus request metrics.
    fn use_telemetry(&mut self) -> &mut Self;

    /// Exposes Prometheus metrics at `path` (for example `"/metrics"`).
    fn map_metrics(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>>;

    /// Exposes the live Studio telemetry SSE stream (or JSON snapshot when
    /// `?mode=snapshot` / `Accept: application/json`) at `path` (for example `"/_rustnx/telemetry"`).
    fn map_telemetry(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>>;
}

impl TelemetryWebApplicationExt for WebApplication {
    fn use_telemetry(&mut self) -> &mut Self {
        let metrics = self
            .services()
            .get::<MetricsRegistry>()
            .map(|m| (*m).clone())
            .unwrap_or_default();
        self.use_middleware(move |context, next| {
            run_telemetry_middleware(metrics.clone(), context, next)
        });
        self
    }

    fn map_metrics(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>> {
        let store = self
            .services()
            .get::<TelemetryStore>()
            .map(|s| (*s).clone())
            .unwrap_or_else(|_| TelemetryStore::new(TelemetryOptions::default()));
        let metrics = self
            .services()
            .get::<MetricsRegistry>()
            .map(|m| (*m).clone())
            .unwrap_or_default();

        self.map_get(path, move || {
            let store = store.clone();
            let metrics = metrics.clone();
            async move {
                let body = metrics.render_prometheus(store.options());
                Results::bytes(
                    StatusCode::OK,
                    body,
                    "text/plain; version=0.0.4; charset=utf-8",
                )
            }
        })
    }

    fn map_telemetry(&mut self, path: &str) -> WebResult<RouteHandlerBuilder<'_>> {
        let store = self
            .services()
            .get::<TelemetryStore>()
            .map(|s| (*s).clone())
            .unwrap_or_else(|_| TelemetryStore::new(TelemetryOptions::default()));

        self.map_get(
            path,
            move |ctx: RequestContext, token: CancellationToken| {
                let store = store.clone();
                async move {
                    if wants_snapshot(&ctx) {
                        let snapshot = TelemetrySnapshot {
                            service_name: &store.options().service_name,
                            service_version: &store.options().service_version,
                            spans: store.snapshot(),
                        };
                        return Results::json(StatusCode::OK, &snapshot);
                    }

                    Results::sse_from_broadcast(store.subscribe())
                        .with_event_name("span")
                        .with_keep_alive(Duration::from_secs(15))
                        .with_cancellation(token)
                        .into_response()
                }
            },
        )
    }
}

fn wants_snapshot(ctx: &RequestContext) -> bool {
    if ctx
        .query()
        .is_some_and(|q| q.split('&').any(|pair| pair == "mode=snapshot"))
    {
        return true;
    }
    ctx.headers()
        .get(http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| {
            accept.contains("application/json") && !accept.contains("text/event-stream")
        })
}

async fn run_telemetry_middleware(
    metrics: MetricsRegistry,
    context: RequestContext,
    next: Next,
) -> WebResult<rustnx_web::WebResponse> {
    let parsed = context
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_traceparent);

    let trace_ctx = match parsed {
        Some(tp) => TraceContext {
            trace_id: tp.trace_id,
            span_id: generate_span_id(),
            parent_span_id: Some(tp.parent_span_id),
            trace_flags: normalize_trace_flags(&tp.trace_flags),
        },
        None => TraceContext::root(),
    };

    context.insert_typed_item(trace_ctx.clone());
    // Problem Details `traceId` and error logs use the same id as `X-Trace-Id`.
    context.set_trace_identifier(trace_ctx.trace_id.clone());

    let method = context.method().as_str().to_string();
    let path = context.path().to_string();
    let span = tracing::info_span!(
        "http.request",
        method = %method,
        path = %path,
        trace_id = %trace_ctx.trace_id,
        span_id = %trace_ctx.span_id,
        parent_span_id = trace_ctx.parent_span_id.as_deref().unwrap_or(""),
        status = tracing::field::Empty,
    );

    metrics.inc_in_flight();
    let start = Instant::now();
    let result = CURRENT_TRACE_CONTEXT
        .scope(
            trace_ctx.clone(),
            next.run(context.clone()).instrument(span.clone()),
        )
        .await;
    let elapsed = start.elapsed().as_secs_f64();
    metrics.dec_in_flight();

    match result {
        Ok(mut response) => {
            let status = response.status().as_u16();
            span.record("status", status);
            metrics.record_http_request(&method, status, elapsed);
            inject_trace_headers(response.headers_mut(), &trace_ctx)?;
            Ok(response)
        }
        Err(err) => {
            // The status is known only once the error becomes a response (a 404, a 413, or
            // whatever an exception handler chose): record it and add the trace headers then.
            context.on_starting(move |response| {
                let status = response.status().as_u16();
                span.record("status", status);
                metrics.record_http_request(&method, status, elapsed);
                // Header values built from a generated trace context are always valid.
                let _ = inject_trace_headers(response.headers_mut(), &trace_ctx);
            });
            Err(err)
        }
    }
}

fn inject_trace_headers(headers: &mut HeaderMap, trace_ctx: &TraceContext) -> WebResult<()> {
    let trace_id = HeaderValue::from_str(&trace_ctx.trace_id)
        .map_err(|e| WebError::Internal(e.to_string()))?;
    let traceparent = HeaderValue::from_str(&trace_ctx.to_traceparent())
        .map_err(|e| WebError::Internal(e.to_string()))?;
    headers.insert(HeaderName::from_static("x-trace-id"), trace_id);
    headers.insert(HeaderName::from_static("traceparent"), traceparent);
    Ok(())
}

/// Unused helper kept private to avoid dead_code if needed for future extensions.
#[allow(dead_code)]
fn _assert_send_sync() {
    fn assert<T: Send + Sync>() {}
    assert::<TelemetryStore>();
    assert::<MetricsRegistry>();
    assert::<TelemetryLayer>();
    assert::<HashMap<String, String>>();
}

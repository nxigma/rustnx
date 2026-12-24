use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use bytes::Bytes;
use http::{HeaderMap, Method, Uri};
use rustnx_hosting::{CancellationToken, ServiceProvider};
use serde::de::DeserializeOwned;

use crate::error::{WebError, WebResult};
use crate::extract::{FromBody, FromHeader, FromQuery, FromRequest, FromRoute};
use crate::metadata::RouteMetadata;
use crate::response::WebResponse;

static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);

/// Random per process, so generated trace identifiers do not repeat after a restart or
/// across replicas that write to the same log store.
fn process_trace_prefix() -> u32 {
    static PREFIX: OnceLock<u32> = OnceLock::new();
    *PREFIX.get_or_init(|| {
        let mut bytes = [0u8; 4];
        // On failure the prefix is 0: identifiers stay unique within the process.
        let _ = getrandom::getrandom(&mut bytes);
        u32::from_le_bytes(bytes)
    })
}

type SharedAny = Arc<dyn Any + Send + Sync>;
type OnStartingSync = Box<dyn FnOnce(&mut WebResponse) + Send>;
type OnStartingAsync = Box<
    dyn FnOnce(WebResponse) -> Pin<Box<dyn Future<Output = WebResult<WebResponse>> + Send>> + Send,
>;
type OnCompletedCallback =
    Box<dyn FnOnce(RequestContext) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

enum StartingHook {
    Sync(OnStartingSync),
    Async(OnStartingAsync),
}

#[derive(Default)]
struct RequestLifecycleHooks {
    on_starting: Vec<StartingHook>,
    on_completed: Vec<OnCompletedCallback>,
}

#[derive(Default)]
struct RequestItems {
    named: HashMap<String, SharedAny>,
    typed: HashMap<TypeId, SharedAny>,
}

struct RequestNetworkInfo {
    client_ip: Option<String>,
    scheme: String,
    host: Option<String>,
}

#[derive(Default)]
struct RequestExtras {
    trace_identifier: OnceLock<String>,
    network: OnceLock<Mutex<RequestNetworkInfo>>,
    items: OnceLock<Mutex<RequestItems>>,
    hooks: OnceLock<Mutex<RequestLifecycleHooks>>,
}

pub type HttpContext = RequestContext;

/// Per-request state. Cloning is a single atomic increment on a per-request allocation:
/// nothing here is deep-copied, and no refcount shared across workers is touched.
#[derive(Clone)]
pub struct RequestContext {
    inner: Arc<ContextInner>,
}

struct ContextInner {
    method: Method,
    uri: Uri,
    params: HashMap<String, String>,
    ordered_params: Vec<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
    services: ServiceProvider,
    endpoint_metadata: Option<Arc<RouteMetadata>>,
    /// Shared with the connection that carries this request (or a per-request child token
    /// when a request timeout is configured), so cloning never locks the server's token.
    cancellation_token: Arc<CancellationToken>,
    /// `None` when no request timeout is configured.
    timed_out: Option<Arc<AtomicBool>>,
    initial_client_ip: Option<IpAddr>,
    /// The server rejected the request body (too large, too slow, or unreadable).
    body_rejected: bool,
    extras: RequestExtras,
}

impl RequestContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        method: Method,
        uri: Uri,
        params: HashMap<String, String>,
        ordered_params: Vec<(String, String)>,
        headers: HeaderMap,
        body: Bytes,
        services: ServiceProvider,
        endpoint_metadata: Option<Arc<RouteMetadata>>,
        client_ip: Option<IpAddr>,
        cancellation_token: Arc<CancellationToken>,
        timed_out: Option<Arc<AtomicBool>>,
        body_rejected: bool,
    ) -> Self {
        Self {
            inner: Arc::new(ContextInner {
                method,
                uri,
                params,
                ordered_params,
                headers,
                body,
                services,
                endpoint_metadata,
                cancellation_token,
                timed_out,
                initial_client_ip: client_ip,
                body_rejected,
                extras: RequestExtras::default(),
            }),
        }
    }

    fn network_mutex(&self) -> &Mutex<RequestNetworkInfo> {
        self.inner.extras.network.get_or_init(|| {
            Mutex::new(RequestNetworkInfo {
                client_ip: self.inner.initial_client_ip.map(|ip| ip.to_string()),
                scheme: "http".to_string(),
                host: self.default_host(),
            })
        })
    }

    fn default_host(&self) -> Option<String> {
        self.inner
            .headers
            .get(http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .or_else(|| self.inner.uri.host().map(str::to_string))
    }

    pub fn client_ip(&self) -> Option<String> {
        if let Some(network) = self.inner.extras.network.get() {
            network
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .client_ip
                .clone()
        } else {
            self.inner.initial_client_ip.map(|ip| ip.to_string())
        }
    }

    pub fn set_client_ip(&self, ip: impl Into<String>) {
        self.network_mutex()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .client_ip = Some(ip.into());
    }

    pub fn scheme(&self) -> String {
        if let Some(network) = self.inner.extras.network.get() {
            network
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .scheme
                .clone()
        } else {
            "http".to_string()
        }
    }

    pub fn set_scheme(&self, scheme: impl Into<String>) {
        self.network_mutex()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .scheme = scheme.into();
    }

    pub fn is_https(&self) -> bool {
        if let Some(network) = self.inner.extras.network.get() {
            network
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .scheme
                .eq_ignore_ascii_case("https")
        } else {
            false
        }
    }

    pub fn host(&self) -> Option<String> {
        if let Some(network) = self.inner.extras.network.get() {
            network
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .host
                .clone()
        } else {
            self.default_host()
        }
    }

    pub fn set_host(&self, host: impl Into<String>) {
        self.network_mutex()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .host = Some(host.into());
    }

    pub fn endpoint_metadata(&self) -> Option<&RouteMetadata> {
        self.inner.endpoint_metadata.as_deref()
    }

    /// The correlation id of this request, used as `traceId` in Problem Details and in
    /// error logs: the trace id of an incoming W3C `traceparent`, the trace id `use_telemetry`
    /// started, or else `rustnx-<process>-<sequence>` (a random 8-hex-digit prefix per
    /// process and a counter, so it does not repeat across restarts or replicas).
    pub fn trace_identifier(&self) -> &str {
        self.inner
            .extras
            .trace_identifier
            .get_or_init(|| {
                parse_traceparent_trace_id(&self.inner.headers).unwrap_or_else(|| {
                    let seq = NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed);
                    format!("rustnx-{:08x}-{seq:016x}", process_trace_prefix())
                })
            })
            .as_str()
    }

    /// Sets the [`trace_identifier`](Self::trace_identifier), as tracing middleware does
    /// when it starts a trace. Returns `false`, keeping the current value, if the identifier
    /// was already read or set: register such middleware before anything that logs it.
    pub fn set_trace_identifier(&self, id: impl Into<String>) -> bool {
        self.inner.extras.trace_identifier.set(id.into()).is_ok()
    }

    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.inner.cancellation_token
    }

    pub(crate) fn is_timed_out(&self) -> bool {
        self.inner
            .timed_out
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    pub fn method(&self) -> &Method {
        &self.inner.method
    }

    pub fn uri(&self) -> &Uri {
        &self.inner.uri
    }

    pub fn path(&self) -> &str {
        self.inner.uri.path()
    }

    pub fn query(&self) -> Option<&str> {
        self.inner.uri.query()
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.inner.params.get(name).map(String::as_str)
    }

    pub fn params(&self) -> &HashMap<String, String> {
        &self.inner.params
    }

    pub(crate) fn ordered_params(&self) -> &[(String, String)] {
        &self.inner.ordered_params
    }

    pub fn header(&self, name: impl AsRef<str>) -> Option<&str> {
        self.inner
            .headers
            .get(name.as_ref())
            .and_then(|value| value.to_str().ok())
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.inner.headers
    }

    pub fn body(&self) -> &Bytes {
        &self.inner.body
    }

    /// `true` when the server rejected the request body before the pipeline ran: it was
    /// larger than the body size limit (`413`), arrived too slowly (`408`), or could not be
    /// read (`400`). The middleware pipeline still runs, so CORS headers, logs, and metrics
    /// cover the error response, but [`body`](Self::body) is empty and the endpoint is never
    /// called. Middleware that inspects the body should pass such requests on unchanged.
    pub fn is_body_rejected(&self) -> bool {
        self.inner.body_rejected
    }

    pub fn insert_item<T>(&self, key: impl Into<String>, value: T)
    where
        T: Any + Send + Sync + 'static,
    {
        self.inner
            .extras
            .items
            .get_or_init(|| Mutex::new(RequestItems::default()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .named
            .insert(key.into(), Arc::new(value));
    }

    pub fn get_item<T>(&self, key: &str) -> Option<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let value = self
            .inner
            .extras
            .items
            .get()?
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .named
            .get(key)
            .cloned()?;
        Arc::downcast::<T>(value).ok()
    }

    pub fn remove_item<T>(&self, key: &str) -> Option<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let value = self
            .inner
            .extras
            .items
            .get()?
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .named
            .remove(key)?;
        Arc::downcast::<T>(value).ok()
    }

    pub fn contains_item(&self, key: &str) -> bool {
        let Some(items) = self.inner.extras.items.get() else {
            return false;
        };
        items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .named
            .contains_key(key)
    }

    pub fn insert_typed_item<T>(&self, value: T)
    where
        T: Any + Send + Sync + 'static,
    {
        self.inner
            .extras
            .items
            .get_or_init(|| Mutex::new(RequestItems::default()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .typed
            .insert(TypeId::of::<T>(), Arc::new(value));
    }

    pub fn get_typed_item<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let value = self
            .inner
            .extras
            .items
            .get()?
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .typed
            .get(&TypeId::of::<T>())
            .cloned()?;
        Arc::downcast::<T>(value).ok()
    }

    pub fn remove_typed_item<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let value = self
            .inner
            .extras
            .items
            .get()?
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .typed
            .remove(&TypeId::of::<T>())?;
        Arc::downcast::<T>(value).ok()
    }

    pub fn on_starting<F>(&self, callback: F)
    where
        F: FnOnce(&mut WebResponse) + Send + 'static,
    {
        self.inner
            .extras
            .hooks
            .get_or_init(|| Mutex::new(RequestLifecycleHooks::default()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .on_starting
            .push(StartingHook::Sync(Box::new(callback)));
    }

    pub fn on_starting_async<F, Fut>(&self, callback: F)
    where
        F: FnOnce(WebResponse) -> Fut + Send + 'static,
        Fut: Future<Output = WebResult<WebResponse>> + Send + 'static,
    {
        self.inner
            .extras
            .hooks
            .get_or_init(|| Mutex::new(RequestLifecycleHooks::default()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .on_starting
            .push(StartingHook::Async(Box::new(move |response| {
                Box::pin(callback(response))
            })));
    }

    pub fn on_completed<F, Fut>(&self, callback: F)
    where
        F: FnOnce(RequestContext) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.inner
            .extras
            .hooks
            .get_or_init(|| Mutex::new(RequestLifecycleHooks::default()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .on_completed
            .push(Box::new(move |ctx| Box::pin(callback(ctx))));
    }

    pub(crate) async fn run_on_starting(
        &self,
        mut response: WebResponse,
    ) -> WebResult<WebResponse> {
        let Some(hooks_lock) = self.inner.extras.hooks.get() else {
            return Ok(response);
        };
        let hooks = {
            let mut guard = hooks_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut guard.on_starting)
        };

        for hook in hooks {
            match hook {
                StartingHook::Sync(cb) => cb(&mut response),
                StartingHook::Async(cb) => {
                    response = cb(response).await?;
                }
            }
        }

        Ok(response)
    }

    pub(crate) async fn run_on_completed(&self) {
        let Some(hooks_lock) = self.inner.extras.hooks.get() else {
            return;
        };
        let hooks = {
            let mut guard = hooks_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut guard.on_completed)
        };

        for hook in hooks {
            let _ = futures_catch_unwind(hook(self.clone())).await;
        }
    }

    pub fn json<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned,
    {
        serde_json::from_slice(&self.inner.body)
            .map_err(|error| WebError::BadRequest(error.to_string()))
    }

    pub fn bind_body<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromBody::<T>::from_request(self).map(|FromBody(value)| value)
    }

    pub fn bind_query<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromQuery::<T>::from_request(self).map(|FromQuery(value)| value)
    }

    pub fn bind_route<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromRoute::<T>::from_request(self).map(|FromRoute(value)| value)
    }

    pub fn bind_headers<T>(&self) -> WebResult<T>
    where
        T: DeserializeOwned + 'static,
    {
        FromHeader::<T>::from_request(self).map(|FromHeader(value)| value)
    }

    pub fn services(&self) -> &ServiceProvider {
        &self.inner.services
    }
}

pub(crate) async fn futures_catch_unwind<F>(future: F) -> std::thread::Result<F::Output>
where
    F: Future,
{
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::task::{Context, Poll};

    struct CatchUnwind<Fut>(Fut);

    impl<Fut: Future> Future for CatchUnwind<Fut> {
        type Output = std::thread::Result<Fut::Output>;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            // SAFETY: projections from Pin<&mut CatchUnwind<Fut>> to Pin<&mut Fut> without moving Fut.
            let inner = unsafe { self.map_unchecked_mut(|s| &mut s.0) };
            match catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
                Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
                Ok(Poll::Pending) => Poll::Pending,
                Err(panic_payload) => Poll::Ready(Err(panic_payload)),
            }
        }
    }

    CatchUnwind(future).await
}

pub(crate) fn panic_payload_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_string()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "unexpected panic".to_string()
    }
}

fn parse_traceparent_trace_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("traceparent")?.to_str().ok()?.trim();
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

    Some(trace_id.to_ascii_lowercase())
}

fn is_nonzero_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && value.bytes().any(|b| b != b'0')
}

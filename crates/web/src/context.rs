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

static EMPTY_PARAMS: OnceLock<Arc<HashMap<String, String>>> = OnceLock::new();
static EMPTY_ORDERED_PARAMS: OnceLock<Arc<Vec<(String, String)>>> = OnceLock::new();

pub type HttpContext = RequestContext;

#[derive(Clone)]
pub struct RequestContext {
    method: Method,
    uri: Uri,
    params: Arc<HashMap<String, String>>,
    ordered_params: Arc<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
    services: ServiceProvider,
    endpoint_metadata: Option<Arc<RouteMetadata>>,
    cancellation_token: CancellationToken,
    timed_out: Arc<AtomicBool>,
    initial_client_ip: Option<IpAddr>,
    extras: Arc<RequestExtras>,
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
        cancellation_token: CancellationToken,
        timed_out: Arc<AtomicBool>,
    ) -> Self {
        let params = if params.is_empty() {
            EMPTY_PARAMS
                .get_or_init(|| Arc::new(HashMap::new()))
                .clone()
        } else {
            Arc::new(params)
        };
        let ordered_params = if ordered_params.is_empty() {
            EMPTY_ORDERED_PARAMS
                .get_or_init(|| Arc::new(Vec::new()))
                .clone()
        } else {
            Arc::new(ordered_params)
        };

        Self {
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
            extras: Arc::new(RequestExtras::default()),
        }
    }

    fn network_mutex(&self) -> &Mutex<RequestNetworkInfo> {
        self.extras.network.get_or_init(|| {
            Mutex::new(RequestNetworkInfo {
                client_ip: self.initial_client_ip.map(|ip| ip.to_string()),
                scheme: "http".to_string(),
                host: self.default_host(),
            })
        })
    }

    fn default_host(&self) -> Option<String> {
        self.headers
            .get(http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .or_else(|| self.uri.host().map(str::to_string))
    }

    pub fn client_ip(&self) -> Option<String> {
        if let Some(network) = self.extras.network.get() {
            network
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .client_ip
                .clone()
        } else {
            self.initial_client_ip.map(|ip| ip.to_string())
        }
    }

    pub fn set_client_ip(&self, ip: impl Into<String>) {
        self.network_mutex()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .client_ip = Some(ip.into());
    }

    pub fn scheme(&self) -> String {
        if let Some(network) = self.extras.network.get() {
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
        if let Some(network) = self.extras.network.get() {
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
        if let Some(network) = self.extras.network.get() {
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
        self.endpoint_metadata.as_deref()
    }

    pub fn trace_identifier(&self) -> &str {
        self.extras
            .trace_identifier
            .get_or_init(|| {
                parse_traceparent_trace_id(&self.headers).unwrap_or_else(|| {
                    let seq = NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed);
                    format!("rustnx-{seq:016x}")
                })
            })
            .as_str()
    }

    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.cancellation_token
    }

    pub(crate) fn is_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }

    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    pub fn path(&self) -> &str {
        self.uri.path()
    }

    pub fn query(&self) -> Option<&str> {
        self.uri.query()
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }

    pub fn params(&self) -> &HashMap<String, String> {
        &self.params
    }

    pub(crate) fn ordered_params(&self) -> &[(String, String)] {
        &self.ordered_params
    }

    pub fn header(&self, name: impl AsRef<str>) -> Option<&str> {
        self.headers
            .get(name.as_ref())
            .and_then(|value| value.to_str().ok())
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn body(&self) -> &Bytes {
        &self.body
    }

    pub fn insert_item<T>(&self, key: impl Into<String>, value: T)
    where
        T: Any + Send + Sync + 'static,
    {
        self.extras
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
        let Some(items) = self.extras.items.get() else {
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
        self.extras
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
        self.extras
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
        self.extras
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
        self.extras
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
        let Some(hooks_lock) = self.extras.hooks.get() else {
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
        let Some(hooks_lock) = self.extras.hooks.get() else {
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
        serde_json::from_slice(&self.body).map_err(|error| WebError::BadRequest(error.to_string()))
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
        &self.services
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

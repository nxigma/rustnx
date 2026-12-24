use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use rustnx_auth::{
    API_KEY_SCHEME, ApiKey, ApiKeyCache, ApiKeyStore, ApiKeyStoreFuture,
    AuthRouteHandlerBuilderExt, AuthServiceCollectionExt, AuthWebApplicationExt, Claim,
    ClaimsPrincipal, FromUser, StoredApiKey,
};
use rustnx_web::{Results, WebApplication};

fn get(path: &str, key: Option<&str>) -> Request<Empty<bytes::Bytes>> {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(key) = key {
        builder = builder.header("x-api-key", key);
    }
    builder.body(Empty::new()).unwrap()
}

async fn body(res: rustnx_web::WebResponse) -> String {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The "database": keys by id, and every lookup with the request scope it ran in.
#[derive(Default)]
struct KeyTable {
    keys: Mutex<HashMap<String, StoredApiKey>>,
    lookups: Mutex<Vec<(String, u64)>>,
}

impl KeyTable {
    fn insert(&self, id: &str, stored: StoredApiKey) {
        self.keys.lock().unwrap().insert(id.to_string(), stored);
    }
    fn lookups(&self) -> usize {
        self.lookups.lock().unwrap().len()
    }
}

/// The table as a singleton.
struct Shared(Arc<KeyTable>);

/// A scoped service standing in for the request's `DbContext`.
struct RequestScope(u64);

/// The store, registered scoped: it gets the request's scope like a store using `DbContext`.
struct TableStore {
    table: Arc<KeyTable>,
    scope: Arc<RequestScope>,
}

impl ApiKeyStore for TableStore {
    fn find<'a>(&'a self, id: &'a str) -> ApiKeyStoreFuture<'a> {
        Box::pin(async move {
            self.table
                .lookups
                .lock()
                .unwrap()
                .push((id.to_string(), self.scope.0));
            Ok(self.table.keys.lock().unwrap().get(id).cloned())
        })
    }
}

fn principal(sub: &str, plan: &str) -> ClaimsPrincipal {
    ClaimsPrincipal::authenticated(
        API_KEY_SCHEME,
        vec![Claim::new("sub", sub), Claim::new("plan", plan)],
    )
}

fn app(table: Arc<KeyTable>, ttl: Duration) -> rustnx_web::WebApplication {
    static SCOPES: AtomicU64 = AtomicU64::new(0);
    let mut builder = WebApplication::builder();
    let services = builder.services();
    services.add_instance(Shared(table));
    services.add_scoped(|_| Ok(RequestScope(SCOPES.fetch_add(1, Ordering::SeqCst))));
    services.add_scoped(|ctx| {
        Ok(TableStore {
            table: ctx.get::<Shared>()?.0.clone(),
            scope: ctx.get::<RequestScope>()?,
        })
    });
    services.add_authentication().add_api_key(|o| {
        o.with_store::<TableStore>()
            .with_key_tag("rnx_live")
            .with_cache_ttl(ttl);
    });
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/me", |FromUser(user): FromUser| async move {
        let plan = user.find_first("plan").unwrap_or_default().to_string();
        Results::text(
            StatusCode::OK,
            format!("{}:{plan}", user.subject().unwrap_or("none")),
        )
    })
    .unwrap()
    .require_authorization();
    app
}

#[tokio::test]
async fn stored_keys_authenticate_and_bad_keys_fail() {
    let table = Arc::new(KeyTable::default());
    let alice = ApiKey::generate("rnx_live");
    table.insert(
        &alice.id,
        StoredApiKey::new(&alice.hash, principal("alice", "pro")),
    );
    let expired = ApiKey::generate("rnx_live");
    table.insert(
        &expired.id,
        StoredApiKey::new(&expired.hash, principal("old", "free"))
            .expires_at(SystemTime::now() - Duration::from_secs(1)),
    );
    let app = app(table.clone(), Duration::from_secs(60));

    let ok = app.handle(get("/me", Some(&alice.key))).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(body(ok).await, "alice:pro");

    let wrong_secret = format!("rnx_live_{}_not-the-secret", alice.id);
    let unknown = ApiKey::generate("rnx_live").key;
    let wrong_tag = alice.key.replacen("rnx_live", "rnx_test", 1);
    for key in [
        wrong_secret.as_str(),
        unknown.as_str(),
        wrong_tag.as_str(),
        "garbage",
        expired.key.as_str(),
    ] {
        let res = app.handle(get("/me", Some(key))).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{key}");
    }
    assert_eq!(
        app.handle(get("/me", None)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    // Keys with another tag or no id never reach the store.
    let looked_up: Vec<String> = table
        .lookups
        .lock()
        .unwrap()
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert!(
        !looked_up
            .iter()
            .any(|id| id.contains("test") || id == "garbage")
    );
}

#[tokio::test]
async fn lookups_are_cached_until_invalidated() {
    let table = Arc::new(KeyTable::default());
    let key = ApiKey::generate("rnx_live");
    table.insert(
        &key.id,
        StoredApiKey::new(&key.hash, principal("bob", "free")),
    );
    let app = app(table.clone(), Duration::from_secs(60));

    for _ in 0..3 {
        assert_eq!(
            app.handle(get("/me", Some(&key.key))).await.status(),
            StatusCode::OK
        );
    }
    assert_eq!(table.lookups(), 1, "repeats are served from the cache");

    // Unknown ids are cached too, so they cannot hammer the database.
    let unknown = ApiKey::generate("rnx_live").key;
    for _ in 0..3 {
        app.handle(get("/me", Some(&unknown))).await;
    }
    assert_eq!(table.lookups(), 2);

    // Revoking: the cached entry keeps working until it is invalidated.
    table.keys.lock().unwrap().remove(&key.id);
    assert_eq!(
        app.handle(get("/me", Some(&key.key))).await.status(),
        StatusCode::OK
    );
    app.services()
        .get::<ApiKeyCache>()
        .unwrap()
        .invalidate(&key.id);
    assert_eq!(
        app.handle(get("/me", Some(&key.key))).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(table.lookups(), 3);
}

#[tokio::test]
async fn the_store_runs_in_the_request_scope_and_ttl_zero_disables_caching() {
    let table = Arc::new(KeyTable::default());
    let key = ApiKey::generate("rnx_live");
    table.insert(
        &key.id,
        StoredApiKey::new(&key.hash, principal("carol", "pro")),
    );
    let app = app(table.clone(), Duration::ZERO);

    for _ in 0..2 {
        assert_eq!(
            app.handle(get("/me", Some(&key.key))).await.status(),
            StatusCode::OK
        );
    }
    let lookups = table.lookups.lock().unwrap().clone();
    assert_eq!(lookups.len(), 2, "TTL 0 asks the store every time");
    assert_ne!(lookups[0].1, lookups[1].1, "each request has its own scope");
}

#[tokio::test]
async fn service_validators_resolve_services() {
    struct Keys(&'static str);
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_singleton_instance(Keys("svc-secret"));
    builder.services().add_authentication().add_api_key(|o| {
        o.with_service_validator(|key, services| async move {
            let keys = services.get::<Keys>().ok()?;
            rustnx_auth::constant_time_eq(key.as_bytes(), keys.0.as_bytes())
                .then(|| principal("svc", "internal"))
        });
    });
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/me", |FromUser(user): FromUser| async move {
        Results::text(StatusCode::OK, user.subject().unwrap_or("none").to_string())
    })
    .unwrap()
    .require_authorization();

    let ok = app.handle(get("/me", Some("svc-secret"))).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(body(ok).await, "svc");
    assert_eq!(
        app.handle(get("/me", Some("nope"))).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn one_validation_source_is_required() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let build = |configure: fn(&mut rustnx_auth::ApiKeyOptions)| {
        let mut builder = WebApplication::builder();
        builder
            .services()
            .add_authentication()
            .add_api_key(configure);
        builder.try_build().err().map(|error| error.to_string())
    };
    let error = build(|o| {
        o.with_validator(|_| async { None })
            .with_store::<TableStore>();
    });
    assert!(error.unwrap().contains("takes one of"));
    let error = build(|_| {
        CALLS.fetch_add(1, Ordering::SeqCst);
    });
    assert!(error.unwrap().contains("with_store"));
}

/// A store whose database is down: every lookup fails.
struct BrokenStore(Arc<AtomicUsize>);

impl ApiKeyStore for BrokenStore {
    fn find<'a>(&'a self, _id: &'a str) -> ApiKeyStoreFuture<'a> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("connection refused".to_string()) })
    }
}

#[tokio::test]
async fn store_errors_fail_closed_and_are_not_cached() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut builder = WebApplication::builder();
    let counter = calls.clone();
    builder
        .services()
        .add_singleton(move |_| Ok(BrokenStore(counter.clone())));
    builder.services().add_authentication().add_api_key(|o| {
        o.with_store::<BrokenStore>().with_key_tag("rnx_live");
    });
    builder.services().add_authorization();
    let mut app = builder.build();
    app.use_authentication();
    app.use_authorization();
    app.map_get("/me", || async { Results::ok() })
        .unwrap()
        .require_authorization();

    let key = ApiKey::generate("rnx_live").key;
    for _ in 0..2 {
        let res = app.handle(get("/me", Some(&key))).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(!body(res).await.contains("connection refused"));
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "errors are retried, not cached"
    );
}

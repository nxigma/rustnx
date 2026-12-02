use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tsnx_hosting::{DiError, ServiceCollection, ServiceProvider};

#[derive(Debug)]
struct Singleton {
    value: u8,
}

#[derive(Debug)]
struct Scoped;

#[derive(Debug)]
struct Transient;

trait Greeter: Send + Sync {
    fn greet(&self) -> &'static str;
}

struct EnglishGreeter;

impl Greeter for EnglishGreeter {
    fn greet(&self) -> &'static str {
        "hello"
    }
}

struct GreeterConsumer(Arc<dyn Greeter>);

#[test]
fn singleton_is_shared_across_scopes() {
    let mut services = ServiceCollection::new();
    services.add_singleton::<Singleton, _>(|_| Ok(Singleton { value: 7 }));

    let provider = ServiceProvider::new(services);
    let scope = provider.create_scope();

    let first = provider.get::<Singleton>().unwrap();
    let second = provider.get::<Singleton>().unwrap();
    let third = scope.get::<Singleton>().unwrap();

    assert!(Arc::ptr_eq(&first, &second));
    assert!(Arc::ptr_eq(&first, &third));
    assert_eq!(first.value, 7);
}

#[test]
fn singleton_factory_runs_once_under_concurrency() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();

    let mut services = ServiceCollection::new();
    services.add_singleton::<Singleton, _>(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        Ok(Singleton { value: 9 })
    });

    let provider = Arc::new(ServiceProvider::new(services));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let provider = provider.clone();
            std::thread::spawn(move || provider.get::<Singleton>().unwrap())
        })
        .collect();

    let resolved: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for service in &resolved[1..] {
        assert!(Arc::ptr_eq(&resolved[0], service));
    }
}

#[test]
fn trait_service_can_be_registered_and_resolved() {
    let mut services = ServiceCollection::new();
    services.add_singleton_arc::<dyn Greeter, _>(|_| Ok(Arc::new(EnglishGreeter)));

    let provider = ServiceProvider::new(services);
    let greeter = provider.get_arc::<dyn Greeter>().unwrap();

    assert_eq!(greeter.greet(), "hello");
}

#[test]
fn trait_service_can_be_injected_into_another_service() {
    let mut services = ServiceCollection::new();
    services.add_singleton_arc::<dyn Greeter, _>(|_| Ok(Arc::new(EnglishGreeter)));
    services.add_singleton::<GreeterConsumer, _>(|context| {
        Ok(GreeterConsumer(context.get_arc::<dyn Greeter>()?))
    });

    let provider = ServiceProvider::new(services);
    let consumer = provider.get::<GreeterConsumer>().unwrap();

    assert_eq!(consumer.0.greet(), "hello");
}

#[test]
fn trait_instance_can_be_registered_as_arc() {
    let greeter: Arc<dyn Greeter> = Arc::new(EnglishGreeter);

    let mut services = ServiceCollection::new();
    services.add_instance_arc(greeter.clone());

    let provider = ServiceProvider::new(services);
    let resolved = provider.get_arc::<dyn Greeter>().unwrap();

    assert!(Arc::ptr_eq(&greeter, &resolved));
}

#[test]
fn scoped_service_is_shared_within_scope_only() {
    let mut services = ServiceCollection::new();
    services.add_scoped::<Scoped, _>(|_| Ok(Scoped));

    let provider = ServiceProvider::new(services);
    let first_scope = provider.create_scope();
    let second_scope = provider.create_scope();

    let first = first_scope.get::<Scoped>().unwrap();
    let second = first_scope.get::<Scoped>().unwrap();
    let third = second_scope.get::<Scoped>().unwrap();

    assert!(Arc::ptr_eq(&first, &second));
    assert!(!Arc::ptr_eq(&first, &third));
}

#[test]
fn scoped_service_cannot_be_resolved_from_root() {
    let mut services = ServiceCollection::new();
    services.add_scoped::<Scoped, _>(|_| Ok(Scoped));

    let provider = ServiceProvider::new(services);
    let error = provider.get::<Scoped>().unwrap_err();

    assert!(matches!(error, DiError::ScopedFromRoot(_)));
}

#[test]
fn singleton_cannot_capture_scoped_service() {
    #[derive(Debug)]
    struct Captive(#[allow(dead_code)] Arc<Scoped>);

    let mut services = ServiceCollection::new();
    services.add_scoped::<Scoped, _>(|_| Ok(Scoped));
    services.add_singleton::<Captive, _>(|context| Ok(Captive(context.get::<Scoped>()?)));

    let provider = ServiceProvider::new(services);
    let scope = provider.create_scope();
    let error = scope.get::<Captive>().unwrap_err();

    assert!(matches!(error, DiError::CaptiveDependency { .. }));
}

#[test]
fn transient_service_is_created_each_time() {
    let mut services = ServiceCollection::new();
    services.add_transient::<Transient, _>(|_| Ok(Transient));

    let provider = ServiceProvider::new(services);
    let first = provider.get::<Transient>().unwrap();
    let second = provider.get::<Transient>().unwrap();

    assert!(!Arc::ptr_eq(&first, &second));
}

#[test]
fn instance_registration_returns_same_value() {
    let mut services = ServiceCollection::new();
    services.add_instance(Singleton { value: 42 });

    let provider = ServiceProvider::new(services);
    let first = provider.get::<Singleton>().unwrap();
    let second = provider.get::<Singleton>().unwrap();

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.value, 42);
}

#[test]
fn unregistered_service_returns_error() {
    let provider = ServiceProvider::new(ServiceCollection::new());

    let error = provider.get::<Singleton>().unwrap_err();
    assert!(matches!(error, DiError::NotRegistered(_)));
}

#[test]
fn circular_dependency_is_detected() {
    struct A(#[allow(dead_code)] Arc<B>);
    struct B(#[allow(dead_code)] Arc<A>);

    let mut services = ServiceCollection::new();
    services.add_singleton::<A, _>(|context| Ok(A(context.get::<B>()?)));
    services.add_singleton::<B, _>(|context| Ok(B(context.get::<A>()?)));

    let provider = ServiceProvider::new(services);
    let error = match provider.get::<A>() {
        Ok(_) => panic!("circular dependency should not resolve"),
        Err(error) => error,
    };

    assert!(matches!(error, DiError::CircularDependency(_)));
}

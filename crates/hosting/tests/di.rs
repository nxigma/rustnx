use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnx_hosting::{
    AsyncDispose, DiError, DisposeFuture, ServiceCollection, ServiceInstaller, ServiceProvider,
    ServiceProviderOptions, create_token,
};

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
fn singleton_instance_alias_registers_prebuilt_value() {
    let mut services = ServiceCollection::new();
    services.add_singleton_instance(Singleton { value: 43 });

    let provider = ServiceProvider::new(services);
    let first = provider.get::<Singleton>().unwrap();
    let second = provider.get::<Singleton>().unwrap();

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.value, 43);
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

#[test]
fn multi_registration_supports_get_last_and_get_all() {
    let mut services = ServiceCollection::new();
    services.add_instance(Singleton { value: 1 });
    services.add_instance(Singleton { value: 2 });
    services.add_singleton_arc::<dyn Greeter, _>(|_| Ok(Arc::new(EnglishGreeter)));

    struct FrenchGreeter;
    impl Greeter for FrenchGreeter {
        fn greet(&self) -> &'static str {
            "bonjour"
        }
    }
    services.add_singleton_arc::<dyn Greeter, _>(|_| Ok(Arc::new(FrenchGreeter)));

    let provider = services.build();

    assert_eq!(provider.get::<Singleton>().unwrap().value, 2);
    let all_values: Vec<u8> = provider
        .get_all::<Singleton>()
        .unwrap()
        .into_iter()
        .map(|s| s.value)
        .collect();
    assert_eq!(all_values, vec![1, 2]);

    assert_eq!(
        provider.get_arc::<dyn Greeter>().unwrap().greet(),
        "bonjour"
    );
    let greetings: Vec<&str> = provider
        .get_all_arc::<dyn Greeter>()
        .unwrap()
        .into_iter()
        .map(|g| g.greet())
        .collect();
    assert_eq!(greetings, vec!["hello", "bonjour"]);

    assert!(provider.get_optional::<Scoped>().unwrap().is_none());
}

#[test]
fn tokens_and_service_installers_isolate_registrations() {
    let primary = create_token::<String>("PrimaryConn");
    let replica = create_token::<String>("ReplicaConn");
    let missing = create_token::<String>("Missing");

    struct DatabaseInstaller;
    impl ServiceInstaller for DatabaseInstaller {
        fn install(
            self,
            services: &mut ServiceCollection,
            _config: Option<&rustnx_hosting::Configuration>,
        ) {
            services.add_singleton(|_| Ok(Singleton { value: 99 }));
        }
    }

    let mut services = ServiceCollection::new();
    services.install(DatabaseInstaller);
    services.add_token_instance(primary, "postgres://primary".to_string());
    services.add_token_singleton(replica, |_| Ok("postgres://replica-1".to_string()));
    services.add_token_singleton(replica, |_| Ok("postgres://replica-2".to_string()));

    let provider = services.build();

    assert_eq!(provider.get::<Singleton>().unwrap().value, 99);
    assert_eq!(*provider.get_token(primary).unwrap(), "postgres://primary");
    assert_eq!(
        *provider.get_token(replica).unwrap(),
        "postgres://replica-2"
    );
    assert_eq!(
        provider
            .get_token_all(replica)
            .unwrap()
            .into_iter()
            .map(|s| (*s).clone())
            .collect::<Vec<_>>(),
        vec!["postgres://replica-1", "postgres://replica-2"]
    );
    assert!(provider.get_token_optional(missing).unwrap().is_none());
}

#[test]
fn batch_installers_and_builder_install_forward_configuration() {
    use rustnx_hosting::{Configuration, HostApplicationBuilder, MemoryConfigurationProvider};

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct AuthUrl(String);

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct DbName(String);

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Flag(bool);

    struct AuthInstaller;
    impl ServiceInstaller for AuthInstaller {
        fn install(self, services: &mut ServiceCollection, config: Option<&Configuration>) {
            let url = config
                .and_then(|c| c.get_string("Auth:Url"))
                .unwrap_or_else(|| "http://localhost".to_string());
            services.add_instance(AuthUrl(url));
        }
    }

    struct DbInstaller;
    impl ServiceInstaller for DbInstaller {
        fn install(self, services: &mut ServiceCollection, config: Option<&Configuration>) {
            let name = config
                .and_then(|c| c.get_string("Db:Name"))
                .unwrap_or_else(|| "default".to_string());
            services.add_instance(DbName(name));
        }
    }

    let mut builder = HostApplicationBuilder::new();
    let _ = builder
        .configuration
        .add_provider(MemoryConfigurationProvider::from_pairs([
            ("Auth:Url", "https://auth.example.com"),
            ("Db:Name", "araserp"),
        ]));

    builder.install((
        AuthInstaller,
        DbInstaller,
        Some(|s: &mut ServiceCollection, _cfg: Option<&Configuration>| {
            s.add_instance(Flag(true));
        }),
    ));

    let host = builder.build().unwrap();
    let provider = host.services();
    assert_eq!(
        provider.get::<AuthUrl>().unwrap().0,
        "https://auth.example.com"
    );
    assert_eq!(provider.get::<DbName>().unwrap().0, "araserp");
    assert!(provider.get::<Flag>().unwrap().0);

    // Homogeneous array/vec batching on ServiceCollection
    let mut services = ServiceCollection::new();
    let cfg = Configuration::new();
    let _ = cfg.add_provider(MemoryConfigurationProvider::from_pairs([(
        "Db:Name", "custom",
    )]));
    services.install_all_with_config([DbInstaller], &cfg);
    assert_eq!(services.build().get::<DbName>().unwrap().0, "custom");
}

#[test]
fn validate_on_build_detects_captive_dependency_eagerly() {
    let mut services = ServiceCollection::new();
    services.add_scoped(|_| Ok(Scoped));
    services.add_singleton(|ctx| {
        let _ = ctx.get::<Scoped>()?;
        Ok(Singleton { value: 1 })
    });

    let err = match services
        .build_with_options(ServiceProviderOptions::default().with_validate_on_build(true))
    {
        Ok(_) => panic!("validate_on_build should fail on captive dependency"),
        Err(err) => err,
    };
    assert!(matches!(err, DiError::CaptiveDependency { .. }));
}

#[tokio::test]
async fn async_dispose_runs_in_reverse_creation_order_and_blocks_after_disposal() {
    struct Resource {
        name: &'static str,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl AsyncDispose for Resource {
        fn dispose(&self) -> DisposeFuture<'_> {
            Box::pin(async move {
                self.log.lock().unwrap().push(self.name);
                Ok(())
            })
        }
    }

    let log = Arc::new(Mutex::new(Vec::new()));
    let mut services = ServiceCollection::new();

    let log_s = log.clone();
    services.add_singleton_disposable(move |_| {
        Ok(Resource {
            name: "singleton",
            log: log_s.clone(),
        })
    });

    let log_sc = log.clone();
    services.add_scoped_disposable(move |_| {
        Ok(Resource {
            name: "scoped",
            log: log_sc.clone(),
        })
    });

    let log_tr = log.clone();
    services.add_transient_disposable(move |_| {
        Ok(Resource {
            name: "transient",
            log: log_tr.clone(),
        })
    });

    let root = services.build();
    let scope = root.create_scope();

    let _ = scope.get_all::<Resource>().unwrap();
    scope.dispose().await.unwrap();

    // Scope owns scoped + transient (in reverse order: transient, then scoped)
    assert_eq!(*log.lock().unwrap(), vec!["transient", "scoped"]);
    assert!(matches!(scope.get::<Resource>(), Err(DiError::Disposed)));

    // Root still owns singleton until root.dispose()
    root.dispose().await.unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        vec!["transient", "scoped", "singleton"]
    );
    assert!(matches!(root.get::<Resource>(), Err(DiError::Disposed)));
}

#[tokio::test]
async fn singleton_transient_disposable_dependency_is_owned_by_root_when_resolved_in_scope() {
    struct TransientDep {
        disposed: Arc<Mutex<bool>>,
    }

    impl AsyncDispose for TransientDep {
        fn dispose(&self) -> DisposeFuture<'_> {
            Box::pin(async move {
                *self.disposed.lock().unwrap() = true;
                Ok(())
            })
        }
    }

    struct SingletonHolder {
        _dep: Arc<TransientDep>,
    }

    let disposed = Arc::new(Mutex::new(false));
    let mut services = ServiceCollection::new();
    let disposed_clone = Arc::clone(&disposed);
    services.add_transient_disposable(move |_| {
        Ok(TransientDep {
            disposed: Arc::clone(&disposed_clone),
        })
    });
    services.add_singleton(|ctx| {
        Ok(SingletonHolder {
            _dep: ctx.get::<TransientDep>()?,
        })
    });

    // Build without validate_on_build so the singleton is constructed lazily inside a scope.
    let root = services.build();
    let scope = root.create_scope();
    let _holder = scope.get::<SingletonHolder>().unwrap();

    scope.dispose().await.unwrap();
    assert!(
        !*disposed.lock().unwrap(),
        "transient dependency of a singleton must outlive the triggering scope"
    );

    root.dispose().await.unwrap();
    assert!(*disposed.lock().unwrap());
}

#[tokio::test]
async fn validate_on_build_and_dispose_follow_registration_order() {
    struct First {
        log: Arc<Mutex<Vec<&'static str>>>,
    }
    struct Second {
        log: Arc<Mutex<Vec<&'static str>>>,
    }
    struct Third {
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl AsyncDispose for First {
        fn dispose(&self) -> DisposeFuture<'_> {
            Box::pin(async move {
                self.log.lock().unwrap().push("first");
                Ok(())
            })
        }
    }

    impl AsyncDispose for Second {
        fn dispose(&self) -> DisposeFuture<'_> {
            Box::pin(async move {
                self.log.lock().unwrap().push("second");
                Ok(())
            })
        }
    }

    impl AsyncDispose for Third {
        fn dispose(&self) -> DisposeFuture<'_> {
            Box::pin(async move {
                self.log.lock().unwrap().push("third");
                Ok(())
            })
        }
    }

    let log = Arc::new(Mutex::new(Vec::new()));
    let mut services = ServiceCollection::new();

    let first_log = Arc::clone(&log);
    services.add_singleton_disposable(move |_| {
        Ok(First {
            log: Arc::clone(&first_log),
        })
    });
    let second_log = Arc::clone(&log);
    services.add_singleton_disposable(move |_| {
        Ok(Second {
            log: Arc::clone(&second_log),
        })
    });
    let third_log = Arc::clone(&log);
    services.add_singleton_disposable(move |_| {
        Ok(Third {
            log: Arc::clone(&third_log),
        })
    });

    let provider = services
        .build_with_options(ServiceProviderOptions::default().with_validate_on_build(true))
        .unwrap();
    provider.dispose().await.unwrap();

    assert_eq!(*log.lock().unwrap(), vec!["third", "second", "first"]);
}

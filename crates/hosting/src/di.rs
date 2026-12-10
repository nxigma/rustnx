use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use indexmap::IndexMap;

use crate::config::Configuration;
use crate::error::{DiError, Result};

pub type SharedService = Arc<dyn Any + Send + Sync>;
pub type DisposeFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

pub trait AsyncDispose: Send + Sync + 'static {
    fn dispose(&self) -> DisposeFuture<'_>;
}

struct ArcService<T: ?Sized + Send + Sync + 'static>(Arc<T>);

static NEXT_TOKEN_ID: AtomicU64 = AtomicU64::new(1);

pub struct Token<T: ?Sized + Send + Sync + 'static> {
    id: u64,
    name: &'static str,
    _marker: PhantomData<fn() -> T>,
}

impl<T: ?Sized + Send + Sync + 'static> Clone for Token<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized + Send + Sync + 'static> Copy for Token<T> {}

impl<T: ?Sized + Send + Sync + 'static> PartialEq for Token<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<T: ?Sized + Send + Sync + 'static> Eq for Token<T> {}

impl<T: ?Sized + Send + Sync + 'static> std::fmt::Debug for Token<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Token")
            .field("id", &self.id)
            .field("name", &self.name)
            .finish()
    }
}

impl<T: ?Sized + Send + Sync + 'static> Token<T> {
    pub fn new(name: &'static str) -> Self {
        Self {
            id: NEXT_TOKEN_ID.fetch_add(1, Ordering::Relaxed),
            name,
            _marker: PhantomData,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn name(&self) -> &'static str {
        self.name
    }
}

pub fn create_token<T: ?Sized + Send + Sync + 'static>(name: &'static str) -> Token<T> {
    Token::new(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ServiceKey {
    Type(TypeId),
    Token(u64, TypeId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceLifetime {
    Singleton,
    Scoped,
    Transient,
}

#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct ServiceProviderOptions {
    pub validate_on_build: bool,
}

impl ServiceProviderOptions {
    /// Sets [`Self::validate_on_build`]: construct singletons and check the dependency graph
    /// (including captive dependencies) when the provider is built.
    pub fn with_validate_on_build(mut self, validate_on_build: bool) -> Self {
        self.validate_on_build = validate_on_build;
        self
    }
}

/// Groups cohesive service registrations into a reusable module.
pub trait ServiceInstaller {
    fn install(self, services: &mut ServiceCollection, configuration: Option<&Configuration>);
}

impl<F> ServiceInstaller for F
where
    F: FnOnce(&mut ServiceCollection, Option<&Configuration>),
{
    fn install(self, services: &mut ServiceCollection, configuration: Option<&Configuration>) {
        self(services, configuration);
    }
}

impl<I> ServiceInstaller for Option<I>
where
    I: ServiceInstaller,
{
    fn install(self, services: &mut ServiceCollection, configuration: Option<&Configuration>) {
        if let Some(installer) = self {
            installer.install(services, configuration);
        }
    }
}

impl<I> ServiceInstaller for Vec<I>
where
    I: ServiceInstaller,
{
    fn install(self, services: &mut ServiceCollection, configuration: Option<&Configuration>) {
        for installer in self {
            installer.install(services, configuration);
        }
    }
}

impl<I, const N: usize> ServiceInstaller for [I; N]
where
    I: ServiceInstaller,
{
    fn install(self, services: &mut ServiceCollection, configuration: Option<&Configuration>) {
        for installer in self {
            installer.install(services, configuration);
        }
    }
}

macro_rules! impl_service_installer_tuple {
    ($($name:ident : $idx:tt),+) => {
        impl<$($name),+> ServiceInstaller for ($($name,)+)
        where
            $($name: ServiceInstaller),+
        {
            fn install(
                self,
                services: &mut ServiceCollection,
                configuration: Option<&Configuration>,
            ) {
                $(self.$idx.install(services, configuration);)+
            }
        }
    };
}

impl_service_installer_tuple!(A: 0, B: 1);
impl_service_installer_tuple!(A: 0, B: 1, C: 2);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9, K: 10);
impl_service_installer_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9, K: 10, L: 11);

type Factory = Arc<
    dyn Fn(&mut ResolveContext<'_>) -> Result<(SharedService, Option<Arc<dyn AsyncDispose>>)>
        + Send
        + Sync,
>;

#[derive(Clone)]
struct ServiceDescriptor {
    lifetime: ServiceLifetime,
    name: &'static str,
    factory: Factory,
}

#[derive(Default)]
pub struct ServiceCollection {
    descriptors: IndexMap<ServiceKey, Vec<ServiceDescriptor>>,
    has_scoped_or_transient_disposable: bool,
}

impl ServiceCollection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn install(&mut self, installer: impl ServiceInstaller) -> &mut Self {
        installer.install(self, None);
        self
    }

    pub fn install_with_config(
        &mut self,
        installer: impl ServiceInstaller,
        configuration: &Configuration,
    ) -> &mut Self {
        installer.install(self, Some(configuration));
        self
    }

    pub fn install_all<I, T>(&mut self, installers: T) -> &mut Self
    where
        T: IntoIterator<Item = I>,
        I: ServiceInstaller,
    {
        for installer in installers {
            installer.install(self, None);
        }
        self
    }

    pub fn install_all_with_config<I, T>(
        &mut self,
        installers: T,
        configuration: &Configuration,
    ) -> &mut Self
    where
        T: IntoIterator<Item = I>,
        I: ServiceInstaller,
    {
        for installer in installers {
            installer.install(self, Some(configuration));
        }
        self
    }

    pub fn add_singleton<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_typed(ServiceLifetime::Singleton, factory)
    }

    pub fn add_scoped<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_typed(ServiceLifetime::Scoped, factory)
    }

    pub fn add_transient<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_typed(ServiceLifetime::Transient, factory)
    }

    pub fn add_singleton_disposable<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: AsyncDispose + Any,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_typed_disposable(ServiceLifetime::Singleton, factory)
    }

    pub fn add_scoped_disposable<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: AsyncDispose + Any,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_typed_disposable(ServiceLifetime::Scoped, factory)
    }

    pub fn add_transient_disposable<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: AsyncDispose + Any,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_typed_disposable(ServiceLifetime::Transient, factory)
    }

    pub fn add_instance<T>(&mut self, instance: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        let instance: SharedService = Arc::new(instance);
        let factory: Factory = Arc::new(move |_| Ok((instance.clone(), None)));

        self.push_descriptor(
            ServiceKey::Type(TypeId::of::<T>()),
            ServiceDescriptor {
                lifetime: ServiceLifetime::Singleton,
                name: type_name::<T>(),
                factory,
            },
        );

        self
    }

    /// Registers a pre-built singleton instance.
    ///
    /// This is an alias for [`add_instance`](Self::add_instance) for call sites
    /// that read more naturally when the singleton lifetime is explicit.
    pub fn add_singleton_instance<T>(&mut self, instance: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        self.add_instance(instance)
    }

    pub fn add_singleton_arc<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<Arc<T>> + Send + Sync + 'static,
    {
        self.add_arc(ServiceLifetime::Singleton, factory)
    }

    pub fn add_scoped_arc<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<Arc<T>> + Send + Sync + 'static,
    {
        self.add_arc(ServiceLifetime::Scoped, factory)
    }

    pub fn add_transient_arc<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<Arc<T>> + Send + Sync + 'static,
    {
        self.add_arc(ServiceLifetime::Transient, factory)
    }

    pub fn add_instance_arc<T>(&mut self, instance: Arc<T>) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
    {
        self.add_arc(ServiceLifetime::Singleton, move |_| Ok(instance.clone()))
    }

    pub fn add_token_singleton<T, F>(&mut self, token: Token<T>, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_token(token, ServiceLifetime::Singleton, factory)
    }

    pub fn add_token_scoped<T, F>(&mut self, token: Token<T>, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_token(token, ServiceLifetime::Scoped, factory)
    }

    pub fn add_token_transient<T, F>(&mut self, token: Token<T>, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add_token(token, ServiceLifetime::Transient, factory)
    }

    pub fn add_token_instance<T>(&mut self, token: Token<T>, instance: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        let instance: SharedService = Arc::new(instance);
        let factory: Factory = Arc::new(move |_| Ok((instance.clone(), None)));

        self.push_descriptor(
            ServiceKey::Token(token.id(), TypeId::of::<T>()),
            ServiceDescriptor {
                lifetime: ServiceLifetime::Singleton,
                name: token.name(),
                factory,
            },
        );

        self
    }

    pub fn build(self) -> ServiceProvider {
        ServiceProvider::new(self)
    }

    pub fn build_with_options(self, options: ServiceProviderOptions) -> Result<ServiceProvider> {
        ServiceProvider::try_new(self, options)
    }

    fn add_token<T, F>(
        &mut self,
        token: Token<T>,
        lifetime: ServiceLifetime,
        factory: F,
    ) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        let factory: Factory = Arc::new(move |context| {
            let service = factory(context)?;
            Ok((Arc::new(service) as SharedService, None))
        });

        if lifetime != ServiceLifetime::Singleton {
            self.has_scoped_or_transient_disposable = true;
        }
        self.push_descriptor(
            ServiceKey::Token(token.id(), TypeId::of::<T>()),
            ServiceDescriptor {
                lifetime,
                name: token.name(),
                factory,
            },
        );

        self
    }

    fn add_arc<T, F>(&mut self, lifetime: ServiceLifetime, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<Arc<T>> + Send + Sync + 'static,
    {
        let factory: Factory = Arc::new(move |context| {
            let service = factory(context)?;
            Ok((Arc::new(ArcService(service)) as SharedService, None))
        });

        if lifetime != ServiceLifetime::Singleton {
            self.has_scoped_or_transient_disposable = true;
        }
        self.push_descriptor(
            ServiceKey::Type(TypeId::of::<ArcService<T>>()),
            ServiceDescriptor {
                lifetime,
                name: type_name::<T>(),
                factory,
            },
        );

        self
    }

    fn add_typed<T, F>(&mut self, lifetime: ServiceLifetime, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        let factory: Factory = Arc::new(move |context| {
            let service = factory(context)?;
            Ok((Arc::new(service) as SharedService, None))
        });

        self.push_descriptor(
            ServiceKey::Type(TypeId::of::<T>()),
            ServiceDescriptor {
                lifetime,
                name: type_name::<T>(),
                factory,
            },
        );

        self
    }

    fn add_typed_disposable<T, F>(&mut self, lifetime: ServiceLifetime, factory: F) -> &mut Self
    where
        T: AsyncDispose + Any,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        let factory: Factory = Arc::new(move |context| {
            let service = Arc::new(factory(context)?);
            let disposable: Arc<dyn AsyncDispose> = service.clone();
            Ok((service as SharedService, Some(disposable)))
        });

        if lifetime != ServiceLifetime::Singleton {
            self.has_scoped_or_transient_disposable = true;
        }
        self.push_descriptor(
            ServiceKey::Type(TypeId::of::<T>()),
            ServiceDescriptor {
                lifetime,
                name: type_name::<T>(),
                factory,
            },
        );

        self
    }

    fn push_descriptor(&mut self, key: ServiceKey, descriptor: ServiceDescriptor) {
        if descriptor.lifetime == ServiceLifetime::Scoped {
            self.has_scoped_or_transient_disposable = true;
        }
        self.descriptors.entry(key).or_default().push(descriptor);
    }
}

struct RegisteredEntry {
    descriptor: ServiceDescriptor,
    singleton_cell: Arc<OnceLock<Result<SharedService>>>,
}

struct ProviderInner {
    entries: IndexMap<ServiceKey, Vec<RegisteredEntry>>,
    root_disposables: Mutex<Vec<Arc<dyn AsyncDispose>>>,
    needs_request_scope: bool,
}

#[derive(Clone)]
pub struct ServiceProvider {
    inner: Arc<ProviderInner>,
    scoped: Arc<Mutex<HashMap<(ServiceKey, usize), SharedService>>>,
    scoped_disposables: Arc<Mutex<Vec<Arc<dyn AsyncDispose>>>>,
    disposed: Arc<AtomicBool>,
    is_root: bool,
}

impl ServiceProvider {
    pub fn new(collection: ServiceCollection) -> Self {
        Self::build_internal(collection)
    }

    pub fn try_new(collection: ServiceCollection, options: ServiceProviderOptions) -> Result<Self> {
        let provider = Self::build_internal(collection);
        if options.validate_on_build {
            provider.validate_singletons()?;
        }
        Ok(provider)
    }

    fn build_internal(collection: ServiceCollection) -> Self {
        let needs_request_scope = collection.has_scoped_or_transient_disposable;
        let entries = collection
            .descriptors
            .into_iter()
            .map(|(key, descriptors)| {
                let list = descriptors
                    .into_iter()
                    .map(|descriptor| RegisteredEntry {
                        descriptor,
                        singleton_cell: Arc::new(OnceLock::new()),
                    })
                    .collect();
                (key, list)
            })
            .collect();

        Self {
            inner: Arc::new(ProviderInner {
                entries,
                root_disposables: Mutex::new(Vec::new()),
                needs_request_scope,
            }),
            scoped: Arc::new(Mutex::new(HashMap::new())),
            scoped_disposables: Arc::new(Mutex::new(Vec::new())),
            disposed: Arc::new(AtomicBool::new(false)),
            is_root: true,
        }
    }

    fn validate_singletons(&self) -> Result<()> {
        let keys: Vec<(ServiceKey, usize)> = self
            .inner
            .entries
            .iter()
            .flat_map(|(key, list)| {
                list.iter()
                    .enumerate()
                    .filter(|(_, entry)| entry.descriptor.lifetime == ServiceLifetime::Singleton)
                    .map(move |(idx, _)| (*key, idx))
            })
            .collect();

        for (key, idx) in keys {
            let entry = &self.inner.entries[&key][idx];
            let mut stack = Vec::new();
            self.resolve_entry(key, idx, entry, &mut stack, None)?;
        }

        Ok(())
    }

    /// Returns `true` if any registered service requires a per-request scope or disposal.
    pub fn needs_request_scope(&self) -> bool {
        self.inner.needs_request_scope
    }

    pub fn create_scope(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            scoped: Arc::new(Mutex::new(HashMap::new())),
            scoped_disposables: Arc::new(Mutex::new(Vec::new())),
            disposed: Arc::new(AtomicBool::new(false)),
            is_root: false,
        }
    }

    pub async fn dispose(&self) -> Result<()> {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let instances: Vec<Arc<dyn AsyncDispose>> = if self.is_root {
            let scoped_items = {
                let mut guard = self
                    .scoped_disposables
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::take(&mut *guard)
            };
            let root_items = {
                let mut guard = self
                    .inner
                    .root_disposables
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::take(&mut *guard)
            };
            scoped_items.into_iter().chain(root_items).collect()
        } else {
            let mut guard = self
                .scoped_disposables
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };

        let mut errors = Vec::new();
        for instance in instances.into_iter().rev() {
            if let Err(err) = instance.dispose().await {
                errors.push(err.to_string());
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(DiError::DisposeFailed(errors.join("; ")))
        }
    }

    pub fn get<T>(&self) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve::<T>(&mut stack, None)
    }

    pub fn get_optional<T>(&self) -> Result<Option<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        if self.disposed.load(Ordering::SeqCst) {
            return Err(DiError::Disposed);
        }
        let key = ServiceKey::Type(TypeId::of::<T>());
        if !self.inner.entries.contains_key(&key) {
            return Ok(None);
        }
        self.get::<T>().map(Some)
    }

    pub fn get_all<T>(&self) -> Result<Vec<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve_all_typed::<T>(&mut stack, None)
    }

    pub fn get_arc<T>(&self) -> Result<Arc<T>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve_arc::<T>(&mut stack, None)
    }

    pub fn get_optional_arc<T>(&self) -> Result<Option<Arc<T>>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        if self.disposed.load(Ordering::SeqCst) {
            return Err(DiError::Disposed);
        }
        let key = ServiceKey::Type(TypeId::of::<ArcService<T>>());
        if !self.inner.entries.contains_key(&key) {
            return Ok(None);
        }
        self.get_arc::<T>().map(Some)
    }

    pub fn get_all_arc<T>(&self) -> Result<Vec<Arc<T>>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve_all_arc::<T>(&mut stack, None)
    }

    pub fn get_token<T>(&self, token: Token<T>) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve_token::<T>(token, &mut stack, None)
    }

    pub fn get_token_optional<T>(&self, token: Token<T>) -> Result<Option<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        if self.disposed.load(Ordering::SeqCst) {
            return Err(DiError::Disposed);
        }
        let key = ServiceKey::Token(token.id(), TypeId::of::<T>());
        if !self.inner.entries.contains_key(&key) {
            return Ok(None);
        }
        self.get_token::<T>(token).map(Some)
    }

    pub fn get_token_all<T>(&self, token: Token<T>) -> Result<Vec<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve_all_token::<T>(token, &mut stack, None)
    }

    fn resolve<T>(
        &self,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let key = ServiceKey::Type(TypeId::of::<T>());
        let name = type_name::<T>();
        let service = self.resolve_last_entry(key, name, stack, current_singleton)?;
        Arc::downcast::<T>(service).map_err(|_| DiError::TypeMismatch(name))
    }

    fn resolve_all_typed<T>(
        &self,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Vec<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        let key = ServiceKey::Type(TypeId::of::<T>());
        let name = type_name::<T>();
        let services = self.resolve_all_entries(key, stack, current_singleton)?;
        services
            .into_iter()
            .map(|svc| Arc::downcast::<T>(svc).map_err(|_| DiError::TypeMismatch(name)))
            .collect()
    }

    fn resolve_arc<T>(
        &self,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Arc<T>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        let key = ServiceKey::Type(TypeId::of::<ArcService<T>>());
        let name = type_name::<T>();
        let service = self.resolve_last_entry(key, name, stack, current_singleton)?;
        let service =
            Arc::downcast::<ArcService<T>>(service).map_err(|_| DiError::TypeMismatch(name))?;
        Ok(service.0.clone())
    }

    fn resolve_all_arc<T>(
        &self,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Vec<Arc<T>>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        let key = ServiceKey::Type(TypeId::of::<ArcService<T>>());
        let name = type_name::<T>();
        let services = self.resolve_all_entries(key, stack, current_singleton)?;
        services
            .into_iter()
            .map(|svc| {
                Arc::downcast::<ArcService<T>>(svc)
                    .map(|wrapped| wrapped.0.clone())
                    .map_err(|_| DiError::TypeMismatch(name))
            })
            .collect()
    }

    fn resolve_token<T>(
        &self,
        token: Token<T>,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let key = ServiceKey::Token(token.id(), TypeId::of::<T>());
        let service = self.resolve_last_entry(key, token.name(), stack, current_singleton)?;
        Arc::downcast::<T>(service).map_err(|_| DiError::TypeMismatch(token.name()))
    }

    fn resolve_all_token<T>(
        &self,
        token: Token<T>,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Vec<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        let key = ServiceKey::Token(token.id(), TypeId::of::<T>());
        let services = self.resolve_all_entries(key, stack, current_singleton)?;
        services
            .into_iter()
            .map(|svc| Arc::downcast::<T>(svc).map_err(|_| DiError::TypeMismatch(token.name())))
            .collect()
    }

    fn resolve_last_entry(
        &self,
        key: ServiceKey,
        name: &'static str,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<SharedService> {
        if self.disposed.load(Ordering::SeqCst) {
            return Err(DiError::Disposed);
        }

        let list = self
            .inner
            .entries
            .get(&key)
            .ok_or(DiError::NotRegistered(name))?;

        let idx = list.len().saturating_sub(1);
        let entry = &list[idx];
        self.resolve_entry(key, idx, entry, stack, current_singleton)
    }

    fn resolve_all_entries(
        &self,
        key: ServiceKey,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<Vec<SharedService>> {
        if self.disposed.load(Ordering::SeqCst) {
            return Err(DiError::Disposed);
        }

        let Some(list) = self.inner.entries.get(&key) else {
            return Ok(Vec::new());
        };

        let mut results = Vec::with_capacity(list.len());
        for (idx, entry) in list.iter().enumerate() {
            results.push(self.resolve_entry(key, idx, entry, stack, current_singleton)?);
        }
        Ok(results)
    }

    fn resolve_entry(
        &self,
        key: ServiceKey,
        idx: usize,
        entry: &RegisteredEntry,
        stack: &mut Vec<(ServiceKey, usize)>,
        current_singleton: Option<&'static str>,
    ) -> Result<SharedService> {
        if stack.contains(&(key, idx)) {
            return Err(DiError::CircularDependency(entry.descriptor.name));
        }

        match entry.descriptor.lifetime {
            ServiceLifetime::Singleton => {
                let result = entry.singleton_cell.get_or_init(|| {
                    let (svc, disposable) = resolve_factory(
                        &entry.descriptor,
                        self,
                        stack,
                        (key, idx),
                        Some(entry.descriptor.name),
                    )?;
                    if let Some(disposable) = disposable {
                        self.inner
                            .root_disposables
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(disposable);
                    }
                    Ok(svc)
                });

                match result {
                    Ok(service) => Ok(service.clone()),
                    Err(error) => Err(error.clone()),
                }
            }
            ServiceLifetime::Scoped => {
                if let Some(singleton) = current_singleton {
                    return Err(DiError::CaptiveDependency {
                        singleton,
                        dependency: entry.descriptor.name,
                    });
                }

                if self.is_root {
                    return Err(DiError::ScopedFromRoot(entry.descriptor.name));
                }

                let cached = {
                    self.scoped
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .get(&(key, idx))
                        .cloned()
                };

                if let Some(service) = cached {
                    Ok(service)
                } else {
                    let (service, disposable) =
                        resolve_factory(&entry.descriptor, self, stack, (key, idx), None)?;
                    self.scoped
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert((key, idx), service.clone());
                    if let Some(disposable) = disposable {
                        self.scoped_disposables
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(disposable);
                    }
                    Ok(service)
                }
            }
            ServiceLifetime::Transient => {
                let (service, disposable) = resolve_factory(
                    &entry.descriptor,
                    self,
                    stack,
                    (key, idx),
                    current_singleton,
                )?;
                if let Some(disposable) = disposable {
                    if self.is_root || current_singleton.is_some() {
                        self.inner
                            .root_disposables
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(disposable);
                    } else {
                        self.scoped_disposables
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(disposable);
                    }
                }
                Ok(service)
            }
        }
    }
}

fn resolve_factory(
    descriptor: &ServiceDescriptor,
    provider: &ServiceProvider,
    stack: &mut Vec<(ServiceKey, usize)>,
    stack_key: (ServiceKey, usize),
    singleton: Option<&'static str>,
) -> Result<(SharedService, Option<Arc<dyn AsyncDispose>>)> {
    stack.push(stack_key);
    let result = (descriptor.factory)(&mut ResolveContext {
        provider,
        stack,
        singleton,
    });
    stack.pop();
    result
}

pub struct ResolveContext<'a> {
    provider: &'a ServiceProvider,
    stack: &'a mut Vec<(ServiceKey, usize)>,
    singleton: Option<&'static str>,
}

impl ResolveContext<'_> {
    pub fn get<T>(&mut self) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        self.provider.resolve::<T>(self.stack, self.singleton)
    }

    pub fn get_optional<T>(&mut self) -> Result<Option<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        let key = ServiceKey::Type(TypeId::of::<T>());
        if !self.provider.inner.entries.contains_key(&key) {
            return Ok(None);
        }
        self.get::<T>().map(Some)
    }

    pub fn get_all<T>(&mut self) -> Result<Vec<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        self.provider
            .resolve_all_typed::<T>(self.stack, self.singleton)
    }

    pub fn get_arc<T>(&mut self) -> Result<Arc<T>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        self.provider.resolve_arc::<T>(self.stack, self.singleton)
    }

    pub fn get_all_arc<T>(&mut self) -> Result<Vec<Arc<T>>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        self.provider
            .resolve_all_arc::<T>(self.stack, self.singleton)
    }

    pub fn get_token<T>(&mut self, token: Token<T>) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        self.provider
            .resolve_token::<T>(token, self.stack, self.singleton)
    }

    pub fn get_token_all<T>(&mut self, token: Token<T>) -> Result<Vec<Arc<T>>>
    where
        T: Any + Send + Sync + 'static,
    {
        self.provider
            .resolve_all_token::<T>(token, self.stack, self.singleton)
    }
}

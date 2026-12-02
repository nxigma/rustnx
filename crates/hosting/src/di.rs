use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::error::{DiError, Result};

pub type SharedService = Arc<dyn Any + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceLifetime {
    Singleton,
    Scoped,
    Transient,
}

type Factory = Arc<dyn Fn(&mut ResolveContext<'_>) -> Result<SharedService> + Send + Sync>;

#[derive(Clone)]
struct ServiceDescriptor {
    lifetime: ServiceLifetime,
    factory: Factory,
}

#[derive(Default)]
pub struct ServiceCollection {
    descriptors: HashMap<TypeId, ServiceDescriptor>,
}

impl ServiceCollection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_singleton<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add(ServiceLifetime::Singleton, factory)
    }

    pub fn add_scoped<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add(ServiceLifetime::Scoped, factory)
    }

    pub fn add_transient<T, F>(&mut self, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        self.add(ServiceLifetime::Transient, factory)
    }

    pub fn add_instance<T>(&mut self, instance: T) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
    {
        let instance: SharedService = Arc::new(instance);
        let factory: Factory = Arc::new(move |_| Ok(instance.clone()));

        self.descriptors.insert(
            TypeId::of::<T>(),
            ServiceDescriptor {
                lifetime: ServiceLifetime::Singleton,
                factory,
            },
        );

        self
    }

    fn add<T, F>(&mut self, lifetime: ServiceLifetime, factory: F) -> &mut Self
    where
        T: Any + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<T> + Send + Sync + 'static,
    {
        let factory: Factory = Arc::new(move |context| {
            let service = factory(context)?;
            Ok(Arc::new(service) as SharedService)
        });

        self.descriptors
            .insert(TypeId::of::<T>(), ServiceDescriptor { lifetime, factory });

        self
    }
}

struct ProviderInner {
    descriptors: HashMap<TypeId, ServiceDescriptor>,
    singletons: Mutex<HashMap<TypeId, SharedService>>,
}

#[derive(Clone)]
pub struct ServiceProvider {
    inner: Arc<ProviderInner>,
    scoped: Arc<Mutex<HashMap<TypeId, SharedService>>>,
}

impl ServiceProvider {
    pub fn new(collection: ServiceCollection) -> Self {
        Self {
            inner: Arc::new(ProviderInner {
                descriptors: collection.descriptors,
                singletons: Mutex::new(HashMap::new()),
            }),
            scoped: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn create_scope(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            scoped: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn get<T>(&self) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve::<T>(&mut stack)
    }

    fn resolve<T>(&self, stack: &mut Vec<TypeId>) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let type_id = TypeId::of::<T>();
        let name = type_name::<T>();

        let descriptor = self
            .inner
            .descriptors
            .get(&type_id)
            .cloned()
            .ok_or(DiError::NotRegistered(name))?;

        if stack.contains(&type_id) {
            return Err(DiError::CircularDependency(name));
        }

        let service = match descriptor.lifetime {
            ServiceLifetime::Singleton => {
                let cached = {
                    self.inner
                        .singletons
                        .lock()
                        .expect("singleton cache poisoned")
                        .get(&type_id)
                        .cloned()
                };

                if let Some(service) = cached {
                    service
                } else {
                    let service = resolve_factory(&descriptor, self, stack, type_id)?;
                    self.inner
                        .singletons
                        .lock()
                        .expect("singleton cache poisoned")
                        .insert(type_id, service.clone());
                    service
                }
            }
            ServiceLifetime::Scoped => {
                let cached = {
                    self.scoped
                        .lock()
                        .expect("scoped cache poisoned")
                        .get(&type_id)
                        .cloned()
                };

                if let Some(service) = cached {
                    service
                } else {
                    let service = resolve_factory(&descriptor, self, stack, type_id)?;
                    self.scoped
                        .lock()
                        .expect("scoped cache poisoned")
                        .insert(type_id, service.clone());
                    service
                }
            }
            ServiceLifetime::Transient => resolve_factory(&descriptor, self, stack, type_id)?,
        };

        Arc::downcast::<T>(service).map_err(|_| DiError::TypeMismatch(name))
    }
}

fn resolve_factory(
    descriptor: &ServiceDescriptor,
    provider: &ServiceProvider,
    stack: &mut Vec<TypeId>,
    type_id: TypeId,
) -> Result<SharedService> {
    stack.push(type_id);
    let result = (descriptor.factory)(&mut ResolveContext { provider, stack });
    stack.pop();
    result
}

pub struct ResolveContext<'a> {
    provider: &'a ServiceProvider,
    stack: &'a mut Vec<TypeId>,
}

impl ResolveContext<'_> {
    pub fn get<T>(&mut self) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        self.provider.resolve::<T>(self.stack)
    }
}

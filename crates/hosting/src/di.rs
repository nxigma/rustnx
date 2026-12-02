use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::{DiError, Result};

pub type SharedService = Arc<dyn Any + Send + Sync>;

struct ArcService<T: ?Sized + Send + Sync + 'static>(Arc<T>);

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

    fn add_arc<T, F>(&mut self, lifetime: ServiceLifetime, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: for<'a> Fn(&mut ResolveContext<'a>) -> Result<Arc<T>> + Send + Sync + 'static,
    {
        let factory: Factory = Arc::new(move |context| {
            let service = factory(context)?;
            Ok(Arc::new(ArcService(service)) as SharedService)
        });

        self.descriptors.insert(
            TypeId::of::<ArcService<T>>(),
            ServiceDescriptor { lifetime, factory },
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
    singletons: HashMap<TypeId, Arc<OnceLock<Result<SharedService>>>>,
}

#[derive(Clone)]
pub struct ServiceProvider {
    inner: Arc<ProviderInner>,
    scoped: Arc<Mutex<HashMap<TypeId, SharedService>>>,
    is_root: bool,
}

impl ServiceProvider {
    pub fn new(collection: ServiceCollection) -> Self {
        let descriptors = collection.descriptors;
        let singletons = descriptors
            .keys()
            .map(|type_id| (*type_id, Arc::new(OnceLock::new())))
            .collect();

        Self {
            inner: Arc::new(ProviderInner {
                descriptors,
                singletons,
            }),
            scoped: Arc::new(Mutex::new(HashMap::new())),
            is_root: true,
        }
    }

    pub fn create_scope(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            scoped: Arc::new(Mutex::new(HashMap::new())),
            is_root: false,
        }
    }

    pub fn get<T>(&self) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve::<T>(&mut stack, None)
    }

    pub fn get_arc<T>(&self) -> Result<Arc<T>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        let mut stack = Vec::new();
        self.resolve_arc::<T>(&mut stack, None)
    }

    fn resolve<T>(
        &self,
        stack: &mut Vec<TypeId>,
        current_singleton: Option<&'static str>,
    ) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let type_id = TypeId::of::<T>();
        let name = type_name::<T>();
        let service = self.resolve_descriptor(type_id, name, stack, current_singleton)?;

        Arc::downcast::<T>(service).map_err(|_| DiError::TypeMismatch(name))
    }

    fn resolve_arc<T>(
        &self,
        stack: &mut Vec<TypeId>,
        current_singleton: Option<&'static str>,
    ) -> Result<Arc<T>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        let type_id = TypeId::of::<ArcService<T>>();
        let name = type_name::<T>();
        let service = self.resolve_descriptor(type_id, name, stack, current_singleton)?;
        let service =
            Arc::downcast::<ArcService<T>>(service).map_err(|_| DiError::TypeMismatch(name))?;

        Ok(service.0.clone())
    }

    fn resolve_descriptor(
        &self,
        type_id: TypeId,
        name: &'static str,
        stack: &mut Vec<TypeId>,
        current_singleton: Option<&'static str>,
    ) -> Result<SharedService> {
        let descriptor = self
            .inner
            .descriptors
            .get(&type_id)
            .cloned()
            .ok_or(DiError::NotRegistered(name))?;

        if stack.contains(&type_id) {
            return Err(DiError::CircularDependency(name));
        }

        match descriptor.lifetime {
            ServiceLifetime::Singleton => {
                let cell = self
                    .inner
                    .singletons
                    .get(&type_id)
                    .expect("singleton cell missing for registered service")
                    .clone();

                let result = cell
                    .get_or_init(|| resolve_factory(&descriptor, self, stack, type_id, Some(name)));

                match result {
                    Ok(service) => Ok(service.clone()),
                    Err(error) => Err(error.clone()),
                }
            }
            ServiceLifetime::Scoped => {
                if let Some(singleton) = current_singleton {
                    return Err(DiError::CaptiveDependency {
                        singleton,
                        dependency: name,
                    });
                }

                if self.is_root {
                    return Err(DiError::ScopedFromRoot(name));
                }

                let cached = {
                    self.scoped
                        .lock()
                        .expect("scoped cache poisoned")
                        .get(&type_id)
                        .cloned()
                };

                if let Some(service) = cached {
                    Ok(service)
                } else {
                    let service = resolve_factory(&descriptor, self, stack, type_id, None)?;
                    self.scoped
                        .lock()
                        .expect("scoped cache poisoned")
                        .insert(type_id, service.clone());
                    Ok(service)
                }
            }
            ServiceLifetime::Transient => {
                resolve_factory(&descriptor, self, stack, type_id, current_singleton)
            }
        }
    }
}

fn resolve_factory(
    descriptor: &ServiceDescriptor,
    provider: &ServiceProvider,
    stack: &mut Vec<TypeId>,
    type_id: TypeId,
    singleton: Option<&'static str>,
) -> Result<SharedService> {
    stack.push(type_id);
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
    stack: &'a mut Vec<TypeId>,
    singleton: Option<&'static str>,
}

impl ResolveContext<'_> {
    pub fn get<T>(&mut self) -> Result<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        self.provider.resolve::<T>(self.stack, self.singleton)
    }

    pub fn get_arc<T>(&mut self) -> Result<Arc<T>>
    where
        T: ?Sized + Send + Sync + 'static,
    {
        self.provider.resolve_arc::<T>(self.stack, self.singleton)
    }
}

use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::Arc;

use serde::de::DeserializeOwned;

use crate::config::Configuration;
use crate::di::{ResolveContext, ServiceCollection};
use crate::error::{DiError, Result};

/// Read-only wrapper around a configured and validated options instance `T`.
#[derive(Debug)]
pub struct Options<T>(Arc<T>);

impl<T> Clone for Options<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Options<T> {
    /// Wraps a value in `Options<T>`.
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// Returns a reference to the underlying options value.
    pub fn value(&self) -> &T {
        &self.0
    }

    /// Unwraps the inner `Arc<T>`.
    pub fn into_inner(self) -> Arc<T> {
        self.0
    }
}

impl<T> Deref for Options<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Validator executed at host startup before hosted services start.
pub trait StartupValidator: Send + Sync {
    /// Validates startup state (such as eagerly resolving `Options<T>`).
    fn validate(&self) -> Result<()>;
}

type ConfigureFn<T> = Arc<dyn Fn(&mut T, &mut ResolveContext<'_>) -> Result<()> + Send + Sync>;
type ValidateFn<T> = Arc<dyn Fn(&T) -> std::result::Result<(), String> + Send + Sync>;

struct ConfigureOptions<T>(ConfigureFn<T>);

struct ValidateOptions<T>(ValidateFn<T>);

struct OptionsStartupValidator {
    error_message: Option<String>,
}

impl StartupValidator for OptionsStartupValidator {
    fn validate(&self) -> Result<()> {
        match &self.error_message {
            Some(msg) => Err(DiError::OptionsValidation(msg.clone())),
            None => Ok(()),
        }
    }
}

/// Fluent builder for configuring and validating `Options<T>`.
pub struct OptionsBuilder<'a, T> {
    services: &'a mut ServiceCollection,
    _marker: PhantomData<fn() -> T>,
}

impl<'a, T> OptionsBuilder<'a, T>
where
    T: Default + Send + Sync + 'static,
{
    fn new(services: &'a mut ServiceCollection) -> Self {
        Self {
            services,
            _marker: PhantomData,
        }
    }

    /// Registers a configuration callback for `T`.
    pub fn configure<F>(self, configure: F) -> Self
    where
        F: Fn(&mut T) + Send + Sync + 'static,
    {
        let action = ConfigureOptions(Arc::new(
            move |opts: &mut T, _ctx: &mut ResolveContext<'_>| {
                configure(opts);
                Ok(())
            },
        ));
        self.services.add_instance(action);
        self
    }

    /// Registers a configuration callback that can resolve dependencies from `ResolveContext`.
    pub fn configure_with_deps<F>(self, configure: F) -> Self
    where
        F: Fn(&mut T, &mut ResolveContext<'_>) -> Result<()> + Send + Sync + 'static,
    {
        self.services
            .add_instance(ConfigureOptions(Arc::new(configure)));
        self
    }

    /// Binds a `Configuration` section (resolved from DI) into `T`.
    ///
    /// If `Configuration` is not registered, this is a no-op so defaults remain intact.
    pub fn bind_configuration(self, section: impl Into<String>) -> Self
    where
        T: DeserializeOwned,
    {
        let section = section.into();
        let action = ConfigureOptions(Arc::new(
            move |opts: &mut T, ctx: &mut ResolveContext<'_>| {
                let Some(config) = ctx.get_optional::<Configuration>()? else {
                    return Ok(());
                };
                *opts = config.bind::<T>(&section)?;
                Ok(())
            },
        ));
        self.services.add_instance(action);
        self
    }

    /// Registers a validation callback for `T`.
    pub fn validate<F>(self, validator: F) -> Self
    where
        F: Fn(&T) -> std::result::Result<(), String> + Send + Sync + 'static,
    {
        self.services
            .add_instance(ValidateOptions(Arc::new(validator)));
        self
    }

    /// Registers a `StartupValidator` that resolves and validates `Options<T>` during host startup.
    pub fn validate_on_start(self) -> Self {
        self.services
            .add_singleton_arc::<dyn StartupValidator, _>(|ctx| {
                let error_message = match ctx.get::<Options<T>>() {
                    Ok(_) => None,
                    Err(err) => Some(err.to_string()),
                };
                Ok(Arc::new(OptionsStartupValidator { error_message }))
            });
        self
    }

    /// Returns the underlying `ServiceCollection` for further registrations.
    pub fn services(self) -> &'a mut ServiceCollection {
        self.services
    }
}

/// Extension methods on `ServiceCollection` for registering `Options<T>`.
pub trait OptionsServiceCollectionExt {
    /// Registers `Options<T>` and returns an `OptionsBuilder<T>`.
    fn add_options<T>(&mut self) -> OptionsBuilder<'_, T>
    where
        T: Default + Send + Sync + 'static;

    /// Registers `Options<T>` and applies a configuration callback.
    fn configure_options<T, F>(&mut self, configure: F) -> &mut Self
    where
        T: Default + Send + Sync + 'static,
        F: Fn(&mut T) + Send + Sync + 'static;
}

impl OptionsServiceCollectionExt for ServiceCollection {
    fn add_options<T>(&mut self) -> OptionsBuilder<'_, T>
    where
        T: Default + Send + Sync + 'static,
    {
        self.add_singleton(|ctx| {
            let mut value = T::default();
            for configurator in ctx.get_all::<ConfigureOptions<T>>()? {
                (configurator.0)(&mut value, ctx)?;
            }
            for validator in ctx.get_all::<ValidateOptions<T>>()? {
                if let Err(msg) = (validator.0)(&value) {
                    return Err(DiError::OptionsValidation(msg));
                }
            }
            Ok(Options::new(value))
        });

        OptionsBuilder::new(self)
    }

    fn configure_options<T, F>(&mut self, configure: F) -> &mut Self
    where
        T: Default + Send + Sync + 'static,
        F: Fn(&mut T) + Send + Sync + 'static,
    {
        self.add_options::<T>().configure(configure);
        self
    }
}

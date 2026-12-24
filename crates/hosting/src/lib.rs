#![doc = include_str!("../README.md")]

pub mod config;
pub mod di;
pub mod error;
pub mod host;
pub mod logging;
pub mod options;

pub use config::{
    CommandLineConfigurationProvider, Configuration, ConfigurationProvider, ConfigurationSection,
    EnvironmentVariablesConfigurationProvider, JsonConfigurationProvider,
    MemoryConfigurationProvider,
};
pub use di::{
    AsyncDispose, DisposeFuture, ResolveContext, ServiceCollection, ServiceInstaller,
    ServiceLifetime, ServiceProvider, ServiceProviderOptions, Token, create_token,
};
pub use error::{DiError, Result};
pub use host::{
    BackgroundFuture, BackgroundService, BackgroundServiceExceptionBehavior,
    BackgroundServiceOptions, BackoffOptions, Host, HostApplicationBuilder,
    HostApplicationBuilderSettings, HostApplicationLifetime, HostEnvironment, HostFuture,
    HostOptions, HostServiceCollectionExt, HostedService, RestartExhaustedBehavior, RestartPolicy,
    shutdown_signal,
};
pub use logging::{
    BoxedTracingLayer, LoggingOptions, LoggingServiceCollectionExt, TracingLayerRegistration,
    init_logging, init_logging_from_config, init_logging_with_layers,
};
pub use options::{Options, OptionsBuilder, OptionsServiceCollectionExt, StartupValidator};
pub use tokio_util::sync::CancellationToken;

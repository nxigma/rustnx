use rustnx_hosting::{
    Configuration, DiError, MemoryConfigurationProvider, Options, OptionsServiceCollectionExt,
    ServiceCollection, StartupValidator,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct ServerOptions {
    host: String,
    port: u16,
    workers: usize,
}

#[test]
fn configures_and_composes_multiple_callbacks() {
    let mut services = ServiceCollection::new();
    services
        .add_options::<ServerOptions>()
        .configure(|o| {
            o.host = "127.0.0.1".to_string();
            o.port = 8080;
        })
        .configure(|o| {
            o.workers = 4;
        });

    services.configure_options::<ServerOptions, _>(|o| {
        o.port = 9090;
    });

    let provider = services.build();
    let opts = provider.get::<Options<ServerOptions>>().unwrap();

    assert_eq!(opts.host, "127.0.0.1");
    assert_eq!(opts.port, 9090);
    assert_eq!(opts.workers, 4);
}

#[test]
fn binds_configuration_section_and_validates() {
    let config = Configuration::new();
    config
        .add_provider(MemoryConfigurationProvider::new(json!({
            "Server": {
                "host": "0.0.0.0",
                "port": 3000
            }
        })))
        .unwrap();

    let mut services = ServiceCollection::new();
    services.add_instance(config);
    services
        .add_options::<ServerOptions>()
        .bind_configuration("Server")
        .configure(|o| o.workers = 2)
        .validate(|o| {
            if o.port == 0 {
                Err("port must be greater than zero".to_string())
            } else {
                Ok(())
            }
        });

    let provider = services.build();
    let opts = provider.get::<Options<ServerOptions>>().unwrap();
    assert_eq!(
        *opts.value(),
        ServerOptions {
            host: "0.0.0.0".to_string(),
            port: 3000,
            workers: 2,
        }
    );
}

#[test]
fn validation_failure_returns_options_validation_error() {
    let mut services = ServiceCollection::new();
    services.add_options::<ServerOptions>().validate(|o| {
        if o.port == 0 {
            Err("port cannot be zero".to_string())
        } else {
            Ok(())
        }
    });

    let provider = services.build();
    let err = provider.get::<Options<ServerOptions>>().unwrap_err();
    assert!(matches!(err, DiError::OptionsValidation(msg) if msg.contains("port cannot be zero")));
}

#[test]
fn validate_on_start_registers_startup_validator() {
    let mut services = ServiceCollection::new();
    services
        .add_options::<ServerOptions>()
        .validate(|o| {
            if o.host.is_empty() {
                Err("host is required".to_string())
            } else {
                Ok(())
            }
        })
        .validate_on_start();

    let provider = services.build();
    let validators = provider.get_all_arc::<dyn StartupValidator>().unwrap();
    assert_eq!(validators.len(), 1);
    let err = validators[0].validate().unwrap_err();
    assert!(matches!(err, DiError::OptionsValidation(msg) if msg.contains("host is required")));
}

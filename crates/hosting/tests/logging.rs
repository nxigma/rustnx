use rustnx_hosting::{
    Configuration, HostApplicationBuilder, LoggingOptions, MemoryConfigurationProvider,
};
use serde_json::json;

#[test]
fn logging_options_reads_and_normalizes_configuration_levels() {
    let config = Configuration::new();
    config
        .add_provider(MemoryConfigurationProvider::new(json!({
            "Logging": {
                "LogLevel": {
                    "Default": "Information",
                    "rustnx_web": "Debug",
                    "hyper": "Warning"
                }
            }
        })))
        .unwrap();

    let options = LoggingOptions::from_configuration(&config);
    assert_eq!(options.default_level, "info");
    assert_eq!(
        options.levels.get("rustnx_web").map(String::as_str),
        Some("debug")
    );
    assert_eq!(
        options.levels.get("hyper").map(String::as_str),
        Some("warn")
    );
    assert_eq!(
        options.build_filter_directive(),
        "info,hyper=warn,rustnx_web=debug"
    );
}

#[test]
fn host_builder_registers_logging_options_in_di() {
    let builder = HostApplicationBuilder::new();
    let host = builder.build().unwrap();
    let logging = host.services().get::<LoggingOptions>().unwrap();
    assert_eq!(logging.default_level, "info");
    assert!(tracing::enabled!(tracing::Level::INFO));
}

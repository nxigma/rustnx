use std::collections::HashMap;

use rustnx_hosting::{
    CommandLineConfigurationProvider, Configuration, DiError,
    EnvironmentVariablesConfigurationProvider, JsonConfigurationProvider,
    MemoryConfigurationProvider,
};
use serde::Deserialize;
use serde_json::json;
use tempfile::tempdir;

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
struct DatabaseConfig {
    host: String,
    port: u16,
    ssl: bool,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
struct CorsConfig {
    allowed_origins: Vec<String>,
}

#[test]
fn configuration_layers_override_in_order_and_bind_structs() {
    let dir = tempdir().unwrap();
    let base_path = dir.path().join("appsettings.json");
    let prod_path = dir.path().join("appsettings.Production.json");

    std::fs::write(
        &base_path,
        r#"{
            "Database": { "Host": "localhost", "Port": 5432, "Ssl": false },
            "Cors": { "AllowedOrigins": ["http://localhost:3000"] }
        }"#,
    )
    .unwrap();
    std::fs::write(
        &prod_path,
        r#"{
            "Database": { "Host": "db.prod.internal", "Ssl": true }
        }"#,
    )
    .unwrap();

    let env = HashMap::from([
        ("Database__Port".to_string(), "6432".to_string()),
        (
            "Cors__AllowedOrigins__0".to_string(),
            "https://app.nxigma.dev".to_string(),
        ),
        (
            "Cors__AllowedOrigins__1".to_string(),
            "https://admin.nxigma.dev".to_string(),
        ),
    ]);

    let config = Configuration::new();
    config
        .add_provider(MemoryConfigurationProvider::new(json!({
            "Environment": "Production"
        })))
        .unwrap()
        .add_provider(JsonConfigurationProvider::new(&base_path, false))
        .unwrap()
        .add_provider(JsonConfigurationProvider::new(&prod_path, true))
        .unwrap()
        .add_provider(JsonConfigurationProvider::new(
            dir.path().join("appsettings.Missing.json"),
            true,
        ))
        .unwrap()
        .add_provider(EnvironmentVariablesConfigurationProvider::new().with_source(env))
        .unwrap()
        .add_provider(CommandLineConfigurationProvider::new([
            "--Database:Host=override.cli.internal".to_string(),
        ]))
        .unwrap();

    assert_eq!(
        config.get_string("environment").as_deref(),
        Some("Production")
    );

    let db: DatabaseConfig = config.bind("database").unwrap();
    assert_eq!(
        db,
        DatabaseConfig {
            host: "override.cli.internal".to_string(),
            port: 6432,
            ssl: true,
        }
    );

    let cors: CorsConfig = config.bind("Cors").unwrap();
    assert_eq!(
        cors.allowed_origins,
        vec![
            "https://app.nxigma.dev".to_string(),
            "https://admin.nxigma.dev".to_string(),
        ]
    );
}

#[test]
fn required_missing_json_configuration_file_returns_error() {
    let dir = tempdir().unwrap();
    let config = Configuration::new();
    let err = config
        .add_provider(JsonConfigurationProvider::new(
            dir.path().join("missing.json"),
            false,
        ))
        .unwrap_err();

    assert!(matches!(err, DiError::Configuration(_)));
}

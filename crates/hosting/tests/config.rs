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

#[test]
fn linux_scalar_env_does_not_clobber_object_section_with_same_name() {
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct MailConfig {
        host: String,
        port: u16,
    }

    let dir = tempdir().unwrap();
    let app_json = dir.path().join("appsettings.json");
    std::fs::write(
        &app_json,
        r#"{
            "Mail": { "Host": "smtp.example.com", "Port": 587 }
        }"#,
    )
    .unwrap();

    // Linux shells often set `MAIL=/var/mail/<user>`, while app config defines `"Mail": { ... }`
    // and optional nested env overrides such as `MAIL__PORT`.
    let env = HashMap::from([
        ("MAIL".to_string(), "/var/mail/aras".to_string()),
        ("MAIL__PORT".to_string(), "2525".to_string()),
    ]);

    let config = Configuration::new();
    config
        .add_provider(JsonConfigurationProvider::new(&app_json, false))
        .unwrap()
        .add_provider(EnvironmentVariablesConfigurationProvider::new().with_source(env))
        .unwrap();

    assert_eq!(config.get_string("Mail").as_deref(), Some("/var/mail/aras"));
    assert_eq!(
        config.get_string("Mail:Host").as_deref(),
        Some("smtp.example.com")
    );
    assert_eq!(config.get_string("Mail:Port").as_deref(), Some("2525"));

    let bound: MailConfig = config.bind("Mail").unwrap();
    assert_eq!(
        bound,
        MailConfig {
            host: "smtp.example.com".to_string(),
            port: 2525,
        }
    );
}

#[test]
fn env_only_uppercase_keys_bind_case_insensitively_and_preserve_raw_strings() {
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct MailEnvOnlyConfig {
        host: String,
        port: u16,
        pin: String,
        use_tls: bool,
        connection_string: String,
    }

    let env = HashMap::from([
        ("MAIL__HOST".to_string(), "smtp.prod.internal".to_string()),
        ("MAIL__PORT".to_string(), "587".to_string()),
        ("MAIL__PIN".to_string(), "001234".to_string()),
        ("MAIL__USE_TLS".to_string(), "true".to_string()),
        (
            "MAIL__CONNECTION_STRING".to_string(),
            "postgres://db".to_string(),
        ),
    ]);

    let config = Configuration::new();
    config
        .add_provider(EnvironmentVariablesConfigurationProvider::new().with_source(env))
        .unwrap();

    assert_eq!(config.get_string("mail:pin").as_deref(), Some("001234"));

    let mail: MailEnvOnlyConfig = config.bind("mail").unwrap();
    assert_eq!(
        mail,
        MailEnvOnlyConfig {
            host: "smtp.prod.internal".to_string(),
            port: 587,
            pin: "001234".to_string(),
            use_tls: true,
            connection_string: "postgres://db".to_string(),
        }
    );
}

#[test]
fn env_prefix_matching_is_case_insensitive_and_arrays_sort_numerically() {
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct RootItems {
        items: Vec<String>,
    }

    let env = HashMap::from([
        ("RUSTNX_ITEMS__0".to_string(), "zero".to_string()),
        ("RUSTNX_ITEMS__2".to_string(), "two".to_string()),
        ("RUSTNX_ITEMS__10".to_string(), "ten".to_string()),
        ("OTHER_ITEMS__0".to_string(), "ignored".to_string()),
    ]);

    let config = Configuration::new();
    config
        .add_provider(
            EnvironmentVariablesConfigurationProvider::with_prefix("Rustnx_").with_source(env),
        )
        .unwrap();

    let bound: RootItems = config.bind_root().unwrap();
    assert_eq!(bound.items, vec!["zero", "two", "ten"]);
}

#[test]
fn section_exists_and_get_children_behave_like_aspnet_core() {
    let config = Configuration::new();
    config
        .add_provider(MemoryConfigurationProvider::new(json!({
            "Features": {
                "Alpha": { "Enabled": true },
                "Beta": { "Enabled": false }
            }
        })))
        .unwrap();

    let features = config.get_section("features");
    assert!(features.exists());
    assert!(!config.get_section("missing").exists());

    let alpha = features.get_section("ALPHA");
    assert!(alpha.exists());
    assert_eq!(alpha.path(), "features:ALPHA");
    assert_eq!(alpha.get_string("enabled").as_deref(), Some("true"));

    let child_paths: Vec<String> = features
        .get_children()
        .into_iter()
        .map(|s| s.path().to_string())
        .collect();
    assert_eq!(child_paths, vec!["features:Alpha", "features:Beta"]);
}

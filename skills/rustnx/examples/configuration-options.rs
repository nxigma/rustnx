use rustnx::web::StatusCode;
use rustnx::hosting::{
    EnvironmentVariablesConfigurationProvider, MemoryConfigurationProvider, Options,
    OptionsServiceCollectionExt,
};
use rustnx::web::{FromServices, Results, WebApplication};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct ServerOptions {
    host: String,
    port: u16,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();

    builder
        .configuration()
        .add_provider(MemoryConfigurationProvider::new(json!({
            "Server": { "host": "127.0.0.1", "port": 8080 }
        })))?;
    builder
        .configuration()
        .add_provider(EnvironmentVariablesConfigurationProvider::with_prefix("APP_"))?;

    builder
        .services()
        .add_options::<ServerOptions>()
        .bind_configuration("Server")
        .validate(|options| {
            if options.port == 0 {
                Err("port must be greater than zero".to_string())
            } else {
                Ok(())
            }
        })
        .validate_on_start();

    let mut app = builder.build();

    app.map_get(
        "/config",
        |FromServices(options): FromServices<Options<ServerOptions>>| async move {
            Results::json(StatusCode::OK, options.value())
        },
    )?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}

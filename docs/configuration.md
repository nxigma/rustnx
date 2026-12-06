# Configuration (`rustnx-hosting`)

`rustnx-hosting` provides a layered `Configuration` system where later providers override earlier ones.

## Providers

| Provider | Source |
|---|---|
| `MemoryConfigurationProvider` | In-memory `serde_json::Value` |
| `JsonConfigurationProvider` | JSON file (`optional: true/false`) |
| `EnvironmentVariablesConfigurationProvider` | Process environment variables (`__` maps to `:`, optional prefix filter) |
| `CommandLineConfigurationProvider` | CLI flags (`--key=value`, `--key value`, `--flag`, `key=value`) |

## Layering & Reading Keys

Keys are case-insensitive and use `:` as the hierarchy delimiter:

```rust
use serde_json::json;
use rustnx_hosting::{
    CommandLineConfigurationProvider, Configuration, EnvironmentVariablesConfigurationProvider,
    JsonConfigurationProvider, MemoryConfigurationProvider,
};

let config = Configuration::new();
config.add_provider(MemoryConfigurationProvider::new(json!({
    "Server": { "Host": "127.0.0.1", "Port": 8080 }
})))?;
config.add_provider(JsonConfigurationProvider::new("appsettings.json", true))?;
config.add_provider(EnvironmentVariablesConfigurationProvider::with_prefix("APP_"))?;
config.add_provider(CommandLineConfigurationProvider::new(["--Server:Port=9000"]))?;

let port = config.get_string("Server:Port"); // Some("9000")
```

## Typed Section Binding

Bind any section (or root with `""`) into a `serde::Deserialize` struct via `bind::<T>(section)`:

```rust
use serde::Deserialize;

#[derive(Deserialize)]
struct ServerConfig {
    host: String,
    port: u16,
}

let server: ServerConfig = config.bind("Server")?;
```

Nested environment variables such as `APP_Server__Port=9090` (with prefix `APP_`) or indexed array keys such as `Hosts__0=localhost` are automatically reconstructed into structured JSON during binding.

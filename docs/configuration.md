# Configuration (`rustnx::hosting`)

`rustnx::hosting` provides a layered `Configuration` system where later providers override earlier ones.

## Providers

| Provider | Source |
|---|---|
| `MemoryConfigurationProvider` | In-memory `serde_json::Value` |
| `JsonConfigurationProvider` | JSON file (`optional: true/false`) |
| `EnvironmentVariablesConfigurationProvider` | Process environment variables (`__` maps to `:`, optional prefix filter) |
| `CommandLineConfigurationProvider` | CLI flags (`--key=value`, `--key value`, `--flag`, `key=value`) |

## Layering & Reading Keys

Configuration follows the ASP.NET Core `IConfiguration` + `ConfigurationBinder` model: keys are ASCII case-insensitive, use `:` as the hierarchy delimiter (`__` in environment variables), and store scalar values alongside child keys on the same node. On Linux, OS environment variables such as `MAIL=/var/mail/<user>` coexist cleanly with a `"Mail": { "Host": ... }` section without overwriting child keys, environment variable values retain raw strings (preserving leading zeros such as `"001234"`), and prefix matching in `EnvironmentVariablesConfigurationProvider::with_prefix` is ASCII case-insensitive.

```rust
use serde_json::json;
use rustnx::hosting::{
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

Bind any section (or root via `bind_root::<T>()`) into a `serde::Deserialize` struct via `bind::<T>(section)`. Struct fields and enum variants match configuration keys case-insensitively (including snake_case / PascalCase / SCREAMING_SNAKE_CASE across JSON and environment variables), numeric array indices sort numerically (`0`, `2`, `10`), and `ConfigurationSection` exposes `exists()`, `get_section(key)`, and `get_children()`:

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

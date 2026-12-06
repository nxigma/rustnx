use std::collections::BTreeMap;

use tracing_subscriber::EnvFilter;

use crate::config::Configuration;

/// Configuration options for structured logging (`tracing`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggingOptions {
    /// Default log level (e.g. `"info"`, `"debug"`, `"warn"`).
    pub default_level: String,
    /// Per-target/module log level overrides (e.g. `"rustnx_web" -> "debug"`).
    pub levels: BTreeMap<String, String>,
}

impl Default for LoggingOptions {
    fn default() -> Self {
        Self {
            default_level: "info".to_string(),
            levels: BTreeMap::new(),
        }
    }
}

impl LoggingOptions {
    /// Reads `Logging:LogLevel` entries from [`Configuration`].
    pub fn from_configuration(config: &Configuration) -> Self {
        let mut options = Self::default();
        let Ok(map) = config.bind::<BTreeMap<String, String>>("Logging:LogLevel") else {
            return options;
        };

        for (key, value) in map {
            if key.eq_ignore_ascii_case("Default") {
                options.default_level = normalize_level(&value);
            } else {
                options.levels.insert(key, normalize_level(&value));
            }
        }
        options
    }

    /// Formats an [`EnvFilter`] directive string from these options.
    pub fn build_filter_directive(&self) -> String {
        let mut parts = vec![normalize_level(&self.default_level)];
        for (target, level) in &self.levels {
            parts.push(format!("{target}={}", normalize_level(level)));
        }
        parts.join(",")
    }

    /// Builds a [`tracing_subscriber::EnvFilter`], preferring `RUST_LOG` when set.
    pub fn build_env_filter(&self) -> EnvFilter {
        if let Ok(env_filter) = EnvFilter::try_from_default_env() {
            return env_filter;
        }
        EnvFilter::try_new(self.build_filter_directive()).unwrap_or_else(|_| EnvFilter::new("info"))
    }
}

/// Initializes the global `tracing` subscriber using `options`.
///
/// Returns `true` if this call installed the subscriber, or `false` if one was already set.
pub fn init_logging(options: &LoggingOptions) -> bool {
    let filter = options.build_env_filter();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init()
        .is_ok()
}

/// Reads `Logging:LogLevel` from `config` and initializes the global `tracing` subscriber.
pub fn init_logging_from_config(config: &Configuration) -> bool {
    let options = LoggingOptions::from_configuration(config);
    init_logging(&options)
}

fn normalize_level(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "trace" => "trace".to_string(),
        "debug" => "debug".to_string(),
        "info" | "information" => "info".to_string(),
        "warn" | "warning" => "warn".to_string(),
        "error" | "critical" => "error".to_string(),
        "none" | "off" => "off".to_string(),
        other => other.to_string(),
    }
}

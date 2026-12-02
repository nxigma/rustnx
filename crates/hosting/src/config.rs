use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{DiError, Result};

pub trait ConfigurationProvider: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn load(&self) -> Result<Value>;
}

pub struct MemoryConfigurationProvider {
    data: Value,
}

impl MemoryConfigurationProvider {
    pub fn new(data: Value) -> Self {
        Self { data }
    }

    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: Into<Value>,
    {
        let mut root = Value::Object(Map::new());
        for (key, value) in pairs {
            set_deep_value(&mut root, key.as_ref(), value.into());
        }
        Self { data: root }
    }
}

impl ConfigurationProvider for MemoryConfigurationProvider {
    fn name(&self) -> &str {
        "Memory"
    }

    fn load(&self) -> Result<Value> {
        Ok(self.data.clone())
    }
}

pub struct JsonConfigurationProvider {
    path: PathBuf,
    optional: bool,
}

impl JsonConfigurationProvider {
    pub fn new(path: impl Into<PathBuf>, optional: bool) -> Self {
        Self {
            path: path.into(),
            optional,
        }
    }
}

impl ConfigurationProvider for JsonConfigurationProvider {
    fn name(&self) -> &str {
        "Json"
    }

    fn load(&self) -> Result<Value> {
        if !self.path.exists() {
            if self.optional {
                return Ok(Value::Object(Map::new()));
            }
            return Err(DiError::Configuration(format!(
                "configuration file not found: {}",
                self.path.display()
            )));
        }

        let content = std::fs::read_to_string(&self.path).map_err(|err| {
            DiError::Configuration(format!(
                "failed to read configuration file {}: {err}",
                self.path.display()
            ))
        })?;

        serde_json::from_str::<Value>(&content).map_err(|err| {
            DiError::Configuration(format!(
                "invalid JSON in configuration file {}: {err}",
                self.path.display()
            ))
        })
    }
}

pub struct EnvironmentVariablesConfigurationProvider {
    prefix: String,
    source: Option<HashMap<String, String>>,
}

impl Default for EnvironmentVariablesConfigurationProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl EnvironmentVariablesConfigurationProvider {
    pub fn new() -> Self {
        Self {
            prefix: String::new(),
            source: None,
        }
    }

    pub fn with_prefix(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            source: None,
        }
    }

    pub fn with_source(mut self, source: HashMap<String, String>) -> Self {
        self.source = Some(source);
        self
    }
}

impl ConfigurationProvider for EnvironmentVariablesConfigurationProvider {
    fn name(&self) -> &str {
        "EnvironmentVariables"
    }

    fn load(&self) -> Result<Value> {
        let mut root = Value::Object(Map::new());
        let env_iter: Vec<(String, String)> = match &self.source {
            Some(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            None => std::env::vars().collect(),
        };

        for (raw_key, raw_value) in env_iter {
            let key = if self.prefix.is_empty() {
                raw_key
            } else if let Some(stripped) = raw_key.strip_prefix(&self.prefix) {
                stripped.to_string()
            } else {
                continue;
            };

            let normalized = key.replace("__", ":");
            set_deep_value(&mut root, &normalized, parse_scalar(&raw_value));
        }

        Ok(root)
    }
}

pub struct CommandLineConfigurationProvider {
    args: Vec<String>,
}

impl CommandLineConfigurationProvider {
    pub fn new(args: impl IntoIterator<Item = String>) -> Self {
        Self {
            args: args.into_iter().collect(),
        }
    }
}

impl ConfigurationProvider for CommandLineConfigurationProvider {
    fn name(&self) -> &str {
        "CommandLine"
    }

    fn load(&self) -> Result<Value> {
        let mut root = Value::Object(Map::new());
        let mut index = 0;

        while index < self.args.len() {
            let arg = &self.args[index];
            let key_part = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'));
            let Some(key_part) = key_part else {
                index += 1;
                continue;
            };

            if let Some((key, val)) = key_part.split_once('=') {
                set_deep_value(&mut root, key, parse_scalar(val));
                index += 1;
            } else if index + 1 < self.args.len() && !self.args[index + 1].starts_with('-') {
                set_deep_value(&mut root, key_part, parse_scalar(&self.args[index + 1]));
                index += 2;
            } else {
                set_deep_value(&mut root, key_part, Value::Bool(true));
                index += 1;
            }
        }

        Ok(root)
    }
}

#[derive(Clone, Default)]
pub struct Configuration {
    providers: Arc<RwLock<Vec<Box<dyn ConfigurationProvider>>>>,
    cached_root: Arc<RwLock<Value>>,
}

impl std::fmt::Debug for Configuration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Configuration").finish()
    }
}

impl Configuration {
    pub fn new() -> Self {
        Self {
            providers: Arc::new(RwLock::new(Vec::new())),
            cached_root: Arc::new(RwLock::new(Value::Object(Map::new()))),
        }
    }

    pub fn add_provider<P>(&self, provider: P) -> Result<&Self>
    where
        P: ConfigurationProvider,
    {
        self.providers
            .write()
            .expect("configuration providers poisoned")
            .push(Box::new(provider));
        self.reload()?;
        Ok(self)
    }

    pub fn reload(&self) -> Result<()> {
        let providers = self
            .providers
            .read()
            .expect("configuration providers poisoned");
        let mut merged = Value::Object(Map::new());
        for provider in providers.iter() {
            let layer = provider.load()?;
            merge_values(&mut merged, layer);
        }
        *self
            .cached_root
            .write()
            .expect("configuration cache poisoned") = merged;
        Ok(())
    }

    pub fn get_value(&self, key: &str) -> Option<Value> {
        let root = self
            .cached_root
            .read()
            .expect("configuration cache poisoned");
        lookup_path(&root, key).cloned()
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        match self.get_value(key)? {
            Value::String(s) => Some(s),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }

    pub fn get_section(&self, section: &str) -> ConfigurationSection {
        let data = self
            .get_value(section)
            .unwrap_or_else(|| Value::Object(Map::new()));
        ConfigurationSection {
            path: section.to_string(),
            data,
        }
    }

    pub fn bind<T>(&self, section: &str) -> Result<T>
    where
        T: DeserializeOwned,
    {
        self.get_section(section).bind()
    }

    pub fn bind_root<T>(&self) -> Result<T>
    where
        T: DeserializeOwned,
    {
        let root = self
            .cached_root
            .read()
            .expect("configuration cache poisoned")
            .clone();
        serde_json::from_value(root).map_err(|err| {
            DiError::Configuration(format!("failed to bind root configuration: {err}"))
        })
    }
}

#[derive(Clone, Debug)]
pub struct ConfigurationSection {
    path: String,
    data: Value,
}

impl ConfigurationSection {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn value(&self) -> &Value {
        &self.data
    }

    pub fn get_value(&self, key: &str) -> Option<&Value> {
        lookup_path(&self.data, key)
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        match self.get_value(key)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }

    pub fn bind<T>(&self) -> Result<T>
    where
        T: DeserializeOwned,
    {
        serde_json::from_value(self.data.clone()).map_err(|err| {
            DiError::Configuration(format!(
                "failed to bind configuration section '{}': {err}",
                self.path
            ))
        })
    }
}

fn parse_scalar(raw: &str) -> Value {
    if raw.eq_ignore_ascii_case("true") {
        Value::Bool(true)
    } else if raw.eq_ignore_ascii_case("false") {
        Value::Bool(false)
    } else if let Ok(int) = raw.parse::<i64>() {
        Value::Number(int.into())
    } else if let Ok(float) = raw.parse::<f64>()
        && let Some(num) = serde_json::Number::from_f64(float)
    {
        Value::Number(num)
    } else {
        Value::String(raw.to_string())
    }
}

fn set_deep_value(root: &mut Value, key_path: &str, value: Value) {
    let parts: Vec<&str> = key_path
        .split([':', '.'])
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return;
    }

    let mut current = root;
    for window in parts.windows(2) {
        let part = window[0];
        let next_is_index = window[1].parse::<usize>().is_ok();

        match current {
            Value::Object(map) => {
                let existing_key = find_key_case_insensitive(map, part)
                    .map(str::to_string)
                    .unwrap_or_else(|| part.to_string());
                let entry = map.entry(existing_key).or_insert_with(|| {
                    if next_is_index {
                        Value::Array(Vec::new())
                    } else {
                        Value::Object(Map::new())
                    }
                });
                if next_is_index && !entry.is_array() {
                    *entry = Value::Array(Vec::new());
                } else if !next_is_index && !entry.is_object() {
                    *entry = Value::Object(Map::new());
                }
                current = entry;
            }
            Value::Array(arr) => {
                if let Ok(idx) = part.parse::<usize>() {
                    while arr.len() <= idx {
                        arr.push(Value::Null);
                    }
                    if next_is_index && !arr[idx].is_array() {
                        arr[idx] = Value::Array(Vec::new());
                    } else if !next_is_index && !arr[idx].is_object() {
                        arr[idx] = Value::Object(Map::new());
                    }
                    current = &mut arr[idx];
                } else {
                    return;
                }
            }
            _ => return,
        }
    }

    let last = *parts.last().expect("parts non-empty");
    match current {
        Value::Object(map) => {
            let key = find_key_case_insensitive(map, last)
                .map(str::to_string)
                .unwrap_or_else(|| last.to_string());
            map.insert(key, value);
        }
        Value::Array(arr) => {
            if let Ok(idx) = last.parse::<usize>() {
                while arr.len() <= idx {
                    arr.push(Value::Null);
                }
                arr[idx] = value;
            }
        }
        _ => {}
    }
}

fn lookup_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for part in path.split([':', '.']).filter(|s| !s.is_empty()) {
        match current {
            Value::Object(map) => {
                let key = find_key_case_insensitive(map, part)?;
                current = map.get(key)?;
            }
            Value::Array(arr) => {
                let idx = part.parse::<usize>().ok()?;
                current = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn find_key_case_insensitive<'a>(map: &'a Map<String, Value>, target: &str) -> Option<&'a str> {
    if map.contains_key(target) {
        return map.get_key_value(target).map(|(k, _)| k.as_str());
    }
    map.keys()
        .find(|k| k.eq_ignore_ascii_case(target))
        .map(String::as_str)
}

fn merge_values(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target_map), Value::Object(source_map)) => {
            for (k, v) in source_map {
                let existing_key = find_key_case_insensitive(target_map, &k).map(str::to_string);
                match existing_key {
                    Some(key) => {
                        if let Some(existing) = target_map.get_mut(&key) {
                            merge_values(existing, v);
                        }
                    }
                    None => {
                        target_map.insert(k, v);
                    }
                }
            }
        }
        (Value::Array(target_arr), Value::Array(source_arr)) => {
            for (idx, val) in source_arr.into_iter().enumerate() {
                if idx < target_arr.len() {
                    if !val.is_null() {
                        merge_values(&mut target_arr[idx], val);
                    }
                } else {
                    target_arr.push(val);
                }
            }
        }
        (target_slot, source_val) => {
            *target_slot = source_val;
        }
    }
}

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Value};

use crate::error::{DiError, Result};

pub trait ConfigurationProvider: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn load(&self) -> Result<Value>;

    /// Loads flattened `(key_path, value)` pairs using `:` as hierarchy delimiter.
    ///
    /// Providers that store flat key-value pairs (such as environment variables and CLI args)
    /// override this to preserve both parent scalar values and nested child sections.
    fn load_entries(&self) -> Result<Vec<(String, Value)>> {
        let root = self.load()?;
        let mut out = Vec::new();
        flatten_json_value(&root, String::new(), &mut out);
        Ok(out)
    }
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
        let mut root = ConfigNode::default();
        for (key, value) in pairs {
            root.set_path_compat(key.as_ref(), value.into());
        }
        Self {
            data: root.to_json_value(),
        }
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

    fn load_entries(&self) -> Result<Vec<(String, Value)>> {
        let mut env_iter: Vec<(String, String)> = match &self.source {
            Some(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            None => std::env::vars().collect(),
        };

        // Sort deterministically so case-differing OS env vars (e.g. `Mail` vs `MAIL`) produce
        // consistent ordering across runs on Linux.
        env_iter.sort_by(|(a, _), (b, _)| {
            a.to_ascii_lowercase()
                .cmp(&b.to_ascii_lowercase())
                .then_with(|| a.cmp(b))
        });

        let mut entries = Vec::with_capacity(env_iter.len());
        for (raw_key, raw_value) in env_iter {
            let key = if self.prefix.is_empty() {
                raw_key
            } else if let Some(stripped) = strip_prefix_ignore_ascii_case(&raw_key, &self.prefix) {
                stripped.to_string()
            } else {
                continue;
            };

            if key.is_empty() {
                continue;
            }

            let normalized = key.replace("__", ":");
            entries.push((normalized, Value::String(raw_value)));
        }

        Ok(entries)
    }

    fn load(&self) -> Result<Value> {
        let mut root = ConfigNode::default();
        for (key, value) in self.load_entries()? {
            root.set_path(&key, value);
        }
        Ok(root.to_json_value())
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

    fn load_entries(&self) -> Result<Vec<(String, Value)>> {
        let mut entries = Vec::new();
        let mut index = 0;

        while index < self.args.len() {
            let arg = &self.args[index];
            let key_part = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'));
            let Some(key_part) = key_part else {
                index += 1;
                continue;
            };

            if let Some((key, val)) = key_part.split_once('=') {
                entries.push((key.replace("__", ":"), Value::String(val.to_string())));
                index += 1;
            } else if index + 1 < self.args.len() && !self.args[index + 1].starts_with('-') {
                entries.push((
                    key_part.replace("__", ":"),
                    Value::String(self.args[index + 1].clone()),
                ));
                index += 2;
            } else {
                entries.push((key_part.replace("__", ":"), Value::Bool(true)));
                index += 1;
            }
        }

        Ok(entries)
    }

    fn load(&self) -> Result<Value> {
        let mut root = ConfigNode::default();
        for (key, value) in self.load_entries()? {
            root.set_path(&key, value);
        }
        Ok(root.to_json_value())
    }
}

#[derive(Clone, Debug, Default)]
struct ConfigNode {
    key: String,
    value: Option<Value>,
    children: BTreeMap<String, ConfigNode>,
}

impl ConfigNode {
    fn exists(&self) -> bool {
        self.value.is_some() || !self.children.is_empty()
    }

    fn set_path(&mut self, key_path: &str, value: Value) {
        let parts: Vec<&str> = key_path.split(':').filter(|s| !s.is_empty()).collect();
        self.set_parts(&parts, value);
    }

    fn set_path_compat(&mut self, key_path: &str, value: Value) {
        let parts: Vec<&str> = key_path
            .split([':', '.'])
            .filter(|s| !s.is_empty())
            .collect();
        self.set_parts(&parts, value);
    }

    fn set_parts(&mut self, parts: &[&str], value: Value) {
        if parts.is_empty() {
            return;
        }

        let mut current = self;
        for &part in parts {
            let lower = part.to_ascii_lowercase();
            current = current.children.entry(lower).or_insert_with(|| ConfigNode {
                key: part.to_string(),
                value: None,
                children: BTreeMap::new(),
            });
            // Preserve the most recent casing for display/map iteration while keeping key matching case-insensitive.
            current.key = part.to_string();
        }
        current.value = Some(value);
    }

    fn lookup(&self, path: &str) -> Option<&ConfigNode> {
        if let Some(found) = self.lookup_delim(path, &[':']) {
            return Some(found);
        }
        if path.contains('.') {
            return self.lookup_delim(path, &[':', '.']);
        }
        None
    }

    fn lookup_delim(&self, path: &str, delims: &[char]) -> Option<&ConfigNode> {
        let mut current = self;
        for part in path.split(delims).filter(|s| !s.is_empty()) {
            current = current.children.get(&part.to_ascii_lowercase())?;
        }
        Some(current)
    }

    fn string_value(&self) -> Option<String> {
        value_to_string(self.value.as_ref()?)
    }

    fn to_json_value(&self) -> Value {
        if self.children.is_empty() {
            return self.value.clone().unwrap_or(Value::Null);
        }

        let indexed: Option<Vec<(usize, &ConfigNode)>> = self
            .children
            .values()
            .map(|child| child.key.parse::<usize>().ok().map(|idx| (idx, child)))
            .collect();

        if let Some(mut items) = indexed {
            items.sort_by_key(|(idx, _)| *idx);
            let mut arr = Vec::with_capacity(items.len());
            for (_, child) in items {
                arr.push(child.to_json_value());
            }
            return Value::Array(arr);
        }

        let mut map = Map::with_capacity(self.children.len());
        for child in self.children.values() {
            map.insert(child.key.clone(), child.to_json_value());
        }
        Value::Object(map)
    }
}

#[derive(Clone, Default)]
pub struct Configuration {
    providers: Arc<RwLock<Vec<Box<dyn ConfigurationProvider>>>>,
    cached_root: Arc<RwLock<ConfigNode>>,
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
            cached_root: Arc::new(RwLock::new(ConfigNode::default())),
        }
    }

    pub fn add_provider<P>(&self, provider: P) -> Result<&Self>
    where
        P: ConfigurationProvider,
    {
        self.providers
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(Box::new(provider));
        self.reload()?;
        Ok(self)
    }

    pub fn reload(&self) -> Result<()> {
        let providers = self.providers.read().unwrap_or_else(|p| p.into_inner());
        let mut merged = ConfigNode::default();
        for provider in providers.iter() {
            for (key, value) in provider.load_entries()? {
                merged.set_path(&key, value);
            }
        }
        *self.cached_root.write().unwrap_or_else(|p| p.into_inner()) = merged;
        Ok(())
    }

    pub fn get_value(&self, key: &str) -> Option<Value> {
        let root = self.cached_root.read().unwrap_or_else(|p| p.into_inner());
        root.lookup(key).map(ConfigNode::to_json_value)
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        let root = self.cached_root.read().unwrap_or_else(|p| p.into_inner());
        root.lookup(key).and_then(ConfigNode::string_value)
    }

    pub fn get_section(&self, section: &str) -> ConfigurationSection {
        let root = self.cached_root.read().unwrap_or_else(|p| p.into_inner());
        let node = root.lookup(section).cloned().unwrap_or_default();
        let data = node.to_json_value();
        ConfigurationSection {
            path: section.to_string(),
            node,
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
        let root = self.cached_root.read().unwrap_or_else(|p| p.into_inner());
        T::deserialize(ConfigNodeDeserializer { node: &root }).map_err(|err| {
            DiError::Configuration(format!("failed to bind root configuration: {err}"))
        })
    }
}

#[derive(Clone, Debug)]
pub struct ConfigurationSection {
    path: String,
    node: ConfigNode,
    data: Value,
}

impl ConfigurationSection {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.node.exists()
    }

    pub fn value(&self) -> &Value {
        &self.data
    }

    pub fn get_value(&self, key: &str) -> Option<&Value> {
        lookup_json_value(&self.data, key)
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        self.node.lookup(key).and_then(ConfigNode::string_value)
    }

    pub fn get_section(&self, key: &str) -> ConfigurationSection {
        let node = self.node.lookup(key).cloned().unwrap_or_default();
        let data = node.to_json_value();
        let sub_path = if self.path.is_empty() {
            key.to_string()
        } else {
            format!("{}:{key}", self.path)
        };
        ConfigurationSection {
            path: sub_path,
            node,
            data,
        }
    }

    pub fn get_children(&self) -> Vec<ConfigurationSection> {
        self.node
            .children
            .values()
            .map(|child| {
                let sub_path = if self.path.is_empty() {
                    child.key.clone()
                } else {
                    format!("{}:{}", self.path, child.key)
                };
                ConfigurationSection {
                    path: sub_path,
                    node: child.clone(),
                    data: child.to_json_value(),
                }
            })
            .collect()
    }

    pub fn bind<T>(&self) -> Result<T>
    where
        T: DeserializeOwned,
    {
        T::deserialize(ConfigNodeDeserializer { node: &self.node }).map_err(|err| {
            DiError::Configuration(format!(
                "failed to bind configuration section '{}': {err}",
                self.path
            ))
        })
    }
}

fn flatten_json_value(value: &Value, prefix: String, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            if map.is_empty() {
                if !prefix.is_empty() {
                    out.push((prefix, Value::Object(Map::new())));
                }
                return;
            }
            for (k, v) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}:{k}")
                };
                flatten_json_value(v, path, out);
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                if !prefix.is_empty() {
                    out.push((prefix, Value::Array(Vec::new())));
                }
                return;
            }
            for (idx, v) in arr.iter().enumerate() {
                let path = if prefix.is_empty() {
                    idx.to_string()
                } else {
                    format!("{prefix}:{idx}")
                };
                flatten_json_value(v, path, out);
            }
        }
        scalar => {
            if !prefix.is_empty() {
                out.push((prefix, scalar.clone()));
            }
        }
    }
}

fn strip_prefix_ignore_ascii_case<'a>(raw: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix_len = prefix.len();
    let candidate = raw.get(..prefix_len)?;
    if candidate.eq_ignore_ascii_case(prefix) {
        Some(&raw[prefix_len..])
    } else {
        None
    }
}

fn value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn lookup_json_value<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some(found) = lookup_json_delim(root, path, &[':']) {
        return Some(found);
    }
    if path.contains('.') {
        return lookup_json_delim(root, path, &[':', '.']);
    }
    None
}

fn lookup_json_delim<'a>(root: &'a Value, path: &str, delims: &[char]) -> Option<&'a Value> {
    let mut current = root;
    for part in path.split(delims).filter(|s| !s.is_empty()) {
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
    if let Some((k, _)) = map.get_key_value(target) {
        return Some(k.as_str());
    }
    map.keys()
        .find(|k| k.eq_ignore_ascii_case(target))
        .map(String::as_str)
}

fn normalized_eq_ignore_ascii_case(a: &str, b: &str) -> bool {
    let a_iter = a
        .bytes()
        .filter(|&c| c != b'_')
        .map(|c| c.to_ascii_lowercase());
    let b_iter = b
        .bytes()
        .filter(|&c| c != b'_')
        .map(|c| c.to_ascii_lowercase());
    a_iter.eq(b_iter)
}

fn match_name<'a>(candidates: &'a [&'a str], key: &str) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|&c| c == key)
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|&c| c.eq_ignore_ascii_case(key))
        })
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|&c| normalized_eq_ignore_ascii_case(c, key))
        })
}

struct ConfigNodeDeserializer<'de> {
    node: &'de ConfigNode,
}

impl<'de> ConfigNodeDeserializer<'de> {
    fn scalar_value(&self) -> std::result::Result<&'de Value, serde_json::Error> {
        match &self.node.value {
            Some(v) => Ok(v),
            None if !self.node.children.is_empty() => Err(de::Error::custom(
                "cannot deserialize configuration section with children into scalar value",
            )),
            None => Err(de::Error::custom("missing configuration value")),
        }
    }
}

macro_rules! parse_signed {
    ($self:ident, $ty:ty, $visitor:ident, $visit:ident, $de_method:ident) => {
        match $self.scalar_value()? {
            Value::String(s) => s
                .trim()
                .parse::<$ty>()
                .map_err(|e| de::Error::custom(format!("invalid integer {s:?}: {e}")))
                .and_then(|v| $visitor.$visit(v)),
            Value::Number(n) => match n.as_i64() {
                Some(i) => <$ty>::try_from(i)
                    .map_err(|_| de::Error::custom(format!("integer out of range: {i}")))
                    .and_then(|v| $visitor.$visit(v)),
                None => n.clone().$de_method($visitor),
            },
            other => other.clone().$de_method($visitor),
        }
    };
}

macro_rules! parse_unsigned {
    ($self:ident, $ty:ty, $visitor:ident, $visit:ident, $de_method:ident) => {
        match $self.scalar_value()? {
            Value::String(s) => s
                .trim()
                .parse::<$ty>()
                .map_err(|e| de::Error::custom(format!("invalid integer {s:?}: {e}")))
                .and_then(|v| $visitor.$visit(v)),
            Value::Number(n) => match n.as_u64() {
                Some(u) => <$ty>::try_from(u)
                    .map_err(|_| de::Error::custom(format!("integer out of range: {u}")))
                    .and_then(|v| $visitor.$visit(v)),
                None => n.clone().$de_method($visitor),
            },
            other => other.clone().$de_method($visitor),
        }
    };
}

impl<'de> de::Deserializer<'de> for ConfigNodeDeserializer<'de> {
    type Error = serde_json::Error;

    fn deserialize_any<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.node.to_json_value().deserialize_any(visitor)
    }

    fn deserialize_bool<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.scalar_value()? {
            Value::Bool(b) => visitor.visit_bool(*b),
            Value::String(s) => {
                if s.trim().eq_ignore_ascii_case("true") {
                    visitor.visit_bool(true)
                } else if s.trim().eq_ignore_ascii_case("false") {
                    visitor.visit_bool(false)
                } else {
                    Err(de::Error::custom(format!("invalid boolean value {s:?}")))
                }
            }
            other => other.clone().deserialize_bool(visitor),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_signed!(self, i8, visitor, visit_i8, deserialize_i8)
    }

    fn deserialize_i16<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_signed!(self, i16, visitor, visit_i16, deserialize_i16)
    }

    fn deserialize_i32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_signed!(self, i32, visitor, visit_i32, deserialize_i32)
    }

    fn deserialize_i64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_signed!(self, i64, visitor, visit_i64, deserialize_i64)
    }

    fn deserialize_u8<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_unsigned!(self, u8, visitor, visit_u8, deserialize_u8)
    }

    fn deserialize_u16<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_unsigned!(self, u16, visitor, visit_u16, deserialize_u16)
    }

    fn deserialize_u32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_unsigned!(self, u32, visitor, visit_u32, deserialize_u32)
    }

    fn deserialize_u64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        parse_unsigned!(self, u64, visitor, visit_u64, deserialize_u64)
    }

    fn deserialize_f32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.scalar_value()? {
            Value::String(s) => s
                .trim()
                .parse::<f32>()
                .map_err(|e| de::Error::custom(format!("invalid float {s:?}: {e}")))
                .and_then(|v| visitor.visit_f32(v)),
            other => other.clone().deserialize_f32(visitor),
        }
    }

    fn deserialize_f64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.scalar_value()? {
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .map_err(|e| de::Error::custom(format!("invalid float {s:?}: {e}")))
                .and_then(|v| visitor.visit_f64(v)),
            other => other.clone().deserialize_f64(visitor),
        }
    }

    fn deserialize_char<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.scalar_value()? {
            Value::String(s) => s.as_str().into_deserializer().deserialize_char(visitor),
            other => other.clone().deserialize_char(visitor),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.scalar_value()? {
            Value::String(s) => visitor.visit_borrowed_str(s.as_str()),
            Value::Number(n) => visitor.visit_string(n.to_string()),
            Value::Bool(b) => visitor.visit_string(b.to_string()),
            other => other.clone().deserialize_str(visitor),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        if self.node.children.is_empty() && matches!(self.node.value, None | Some(Value::Null)) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        if !self.node.children.is_empty() {
            let mut items: Vec<(usize, &'de ConfigNode)> = Vec::new();
            for child in self.node.children.values() {
                let idx = child.key.parse::<usize>().map_err(|_| {
                    de::Error::custom(format!(
                        "invalid sequence index key {:?} in configuration array",
                        child.key
                    ))
                })?;
                items.push((idx, child));
            }
            items.sort_by_key(|(idx, _)| *idx);
            let nodes: Vec<&'de ConfigNode> = items.into_iter().map(|(_, n)| n).collect();
            return visitor.visit_seq(NodeSeqAccess {
                iter: nodes.into_iter(),
            });
        }

        match &self.node.value {
            Some(other) => other.clone().deserialize_seq(visitor),
            None => visitor.visit_seq(NodeSeqAccess {
                iter: Vec::new().into_iter(),
            }),
        }
    }

    fn deserialize_map<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        let entries: Vec<(Cow<'de, str>, &'de ConfigNode)> = self
            .node
            .children
            .values()
            .map(|child| (Cow::Borrowed(child.key.as_str()), child))
            .collect();
        visitor.visit_map(NodeMapAccess {
            entries: entries.into_iter(),
            pending_value: None,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        let entries: Vec<(Cow<'de, str>, &'de ConfigNode)> = self
            .node
            .children
            .values()
            .map(|child| {
                let matched = match_name(fields, &child.key).unwrap_or(child.key.as_str());
                (Cow::Borrowed(matched), child)
            })
            .collect();
        visitor.visit_map(NodeMapAccess {
            entries: entries.into_iter(),
            pending_value: None,
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        if self.node.children.is_empty()
            && let Some(Value::String(s)) = &self.node.value
        {
            let matched = match_name(variants, s).unwrap_or(s.as_str());
            return visitor.visit_enum(matched.into_deserializer());
        }
        self.node.to_json_value().deserialize_any(visitor)
    }

    serde::forward_to_deserialize_any! {
        bytes byte_buf unit unit_struct tuple tuple_struct identifier ignored_any
    }
}

struct NodeSeqAccess<'de> {
    iter: std::vec::IntoIter<&'de ConfigNode>,
}

impl<'de> SeqAccess<'de> for NodeSeqAccess<'de> {
    type Error = serde_json::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> std::result::Result<Option<T::Value>, Self::Error> {
        let Some(node) = self.iter.next() else {
            return Ok(None);
        };
        seed.deserialize(ConfigNodeDeserializer { node }).map(Some)
    }
}

struct NodeMapAccess<'de> {
    entries: std::vec::IntoIter<(Cow<'de, str>, &'de ConfigNode)>,
    pending_value: Option<&'de ConfigNode>,
}

impl<'de> MapAccess<'de> for NodeMapAccess<'de> {
    type Error = serde_json::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        let Some((key, node)) = self.entries.next() else {
            return Ok(None);
        };
        self.pending_value = Some(node);
        seed.deserialize(key.as_ref().into_deserializer()).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        let node = self
            .pending_value
            .take()
            .expect("next_value_seed called before next_key_seed");
        seed.deserialize(ConfigNodeDeserializer { node })
    }
}

use std::fmt;

use http::HeaderMap;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};

use crate::error::{BindingIssue, BindingSource, WebError, WebResult};
use crate::router::decode_percent;

#[derive(Debug)]
pub(crate) struct TextDeError {
    source: BindingSource,
    path: Option<String>,
    code: &'static str,
    message: String,
}

impl TextDeError {
    fn new(
        source: BindingSource,
        path: Option<String>,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            source,
            path,
            code,
            message: message.into(),
        }
    }

    fn with_default_path(mut self, path: &str) -> Self {
        if self.path.is_none() {
            self.path = Some(path.to_string());
        }
        self
    }

    fn into_issue(self) -> BindingIssue {
        let message = self.message;
        let mut path = self.path.unwrap_or_else(|| "$".to_string());
        let mut code = self.code;

        if let Some(field) = extract_backticked(&message, "missing field `") {
            path = field.to_string();
            code = "required";
        } else if let Some(field) = extract_backticked(&message, "unknown field `") {
            path = field.to_string();
            code = "unknown_key";
        } else if message.starts_with("unknown variant `") {
            code = "invalid_enum_value";
        }

        BindingIssue::new(self.source, path, code, message)
    }
}

impl fmt::Display for TextDeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TextDeError {}

impl de::Error for TextDeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self {
            source: BindingSource::Query,
            path: None,
            code: "invalid_value",
            message: msg.to_string(),
        }
    }
}

fn extract_backticked<'a>(message: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = message.strip_prefix(prefix)?;
    let end = rest.find('`')?;
    Some(&rest[..end])
}

pub(crate) fn deserialize_route<T>(params: &[(String, String)]) -> WebResult<T>
where
    T: DeserializeOwned,
{
    let de = RouteDeserializer { params };
    T::deserialize(de).map_err(|mut err| {
        err.source = BindingSource::Route;
        WebError::Binding(vec![err.into_issue()])
    })
}

pub(crate) fn deserialize_query<T>(raw_query: Option<&str>) -> WebResult<T>
where
    T: DeserializeOwned,
{
    let entries = parse_query_pairs(raw_query)?;
    let de = MultiMapDeserializer {
        source: BindingSource::Query,
        entries: &entries,
    };
    T::deserialize(de).map_err(|mut err| {
        err.source = BindingSource::Query;
        WebError::Binding(vec![err.into_issue()])
    })
}

pub(crate) fn deserialize_headers<T>(headers: &HeaderMap) -> WebResult<T>
where
    T: DeserializeOwned,
{
    let de = HeaderDeserializer { headers };
    T::deserialize(de).map_err(|mut err| {
        err.source = BindingSource::Header;
        WebError::Binding(vec![err.into_issue()])
    })
}

fn parse_query_pairs(raw_query: Option<&str>) -> WebResult<Vec<(String, Vec<String>)>> {
    let Some(query) = raw_query else {
        return Ok(Vec::new());
    };

    if query.is_empty() {
        return Ok(Vec::new());
    }

    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();

    for segment in query.split('&') {
        if segment.is_empty() {
            continue;
        }

        let (raw_key, raw_val) = match segment.split_once('=') {
            Some((k, v)) => (k, v),
            None => (segment, ""),
        };

        let key = decode_percent(raw_key, true).map_err(|msg| {
            WebError::binding_single(BindingSource::Query, "$", "invalid_query", msg)
        })?;
        let val = decode_percent(raw_val, true).map_err(|msg| {
            WebError::binding_single(BindingSource::Query, &key, "invalid_query", msg)
        })?;

        if let Some((_, existing)) = grouped.iter_mut().find(|(k, _)| k == &key) {
            existing.push(val);
        } else {
            grouped.push((key, vec![val]));
        }
    }

    Ok(grouped)
}

struct RouteDeserializer<'a> {
    params: &'a [(String, String)],
}

impl<'a> RouteDeserializer<'a> {
    fn single_scalar(&self) -> Result<ScalarDeserializer<'a>, TextDeError> {
        match self.params {
            [(name, value)] => Ok(ScalarDeserializer {
                source: BindingSource::Route,
                key: name.as_str(),
                value: value.as_str(),
            }),
            [] => Err(TextDeError::new(
                BindingSource::Route,
                Some("$".to_string()),
                "required",
                "no route parameters found for route extractor",
            )),
            many => Err(TextDeError::new(
                BindingSource::Route,
                Some("$".to_string()),
                "invalid_type",
                format!(
                    "expected 1 route parameter for scalar FromRoute, found {}; use a struct or tuple instead",
                    many.len()
                ),
            )),
        }
    }
}

macro_rules! forward_route_scalar {
    ($method:ident) => {
        fn $method<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            self.single_scalar()?.$method(visitor)
        }
    };
}

impl<'de, 'a> de::Deserializer<'de> for RouteDeserializer<'a> {
    type Error = TextDeError;

    forward_route_scalar!(deserialize_any);
    forward_route_scalar!(deserialize_bool);
    forward_route_scalar!(deserialize_i8);
    forward_route_scalar!(deserialize_i16);
    forward_route_scalar!(deserialize_i32);
    forward_route_scalar!(deserialize_i64);
    forward_route_scalar!(deserialize_i128);
    forward_route_scalar!(deserialize_u8);
    forward_route_scalar!(deserialize_u16);
    forward_route_scalar!(deserialize_u32);
    forward_route_scalar!(deserialize_u64);
    forward_route_scalar!(deserialize_u128);
    forward_route_scalar!(deserialize_f32);
    forward_route_scalar!(deserialize_f64);
    forward_route_scalar!(deserialize_char);
    forward_route_scalar!(deserialize_str);
    forward_route_scalar!(deserialize_string);
    forward_route_scalar!(deserialize_bytes);
    forward_route_scalar!(deserialize_byte_buf);
    forward_route_scalar!(deserialize_identifier);
    forward_route_scalar!(deserialize_ignored_any);

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self.params {
            [] => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.single_scalar()?
            .deserialize_enum(name, variants, visitor)
    }

    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_seq(RouteSeqAccess {
            params: self.params,
            index: 0,
        })
    }

    fn deserialize_tuple<V>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        if self.params.len() != len {
            return Err(TextDeError::new(
                BindingSource::Route,
                Some("$".to_string()),
                "invalid_type",
                format!(
                    "wrong number of route parameters: expected {len}, got {}",
                    self.params.len()
                ),
            ));
        }
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_map(RouteMapAccess {
            params: self.params,
            index: 0,
        })
    }

    fn deserialize_struct<V>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_map(visitor)
    }
}

struct RouteSeqAccess<'a> {
    params: &'a [(String, String)],
    index: usize,
}

impl<'de, 'a> SeqAccess<'de> for RouteSeqAccess<'a> {
    type Error = TextDeError;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        let Some((key, value)) = self.params.get(self.index) else {
            return Ok(None);
        };
        self.index += 1;

        seed.deserialize(ScalarDeserializer {
            source: BindingSource::Route,
            key: key.as_str(),
            value: value.as_str(),
        })
        .map(Some)
        .map_err(|err| err.with_default_path(key))
    }
}

struct RouteMapAccess<'a> {
    params: &'a [(String, String)],
    index: usize,
}

impl<'de, 'a> MapAccess<'de> for RouteMapAccess<'a> {
    type Error = TextDeError;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: DeserializeSeed<'de>,
    {
        let Some((key, _)) = self.params.get(self.index) else {
            return Ok(None);
        };
        seed.deserialize(key.as_str().into_deserializer()).map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let (key, value) = &self.params[self.index];
        self.index += 1;

        seed.deserialize(ScalarDeserializer {
            source: BindingSource::Route,
            key: key.as_str(),
            value: value.as_str(),
        })
        .map_err(|err| err.with_default_path(key))
    }
}

struct MultiMapDeserializer<'a> {
    source: BindingSource,
    entries: &'a [(String, Vec<String>)],
}

impl<'de, 'a> de::Deserializer<'de> for MultiMapDeserializer<'a> {
    type Error = TextDeError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_map(visitor)
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_map(MultiMapAccess {
            source: self.source,
            entries: self.entries,
            index: 0,
        })
    }

    fn deserialize_struct<V>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_map(visitor)
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_some(self)
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf seq tuple tuple_struct enum identifier ignored_any
    }
}

struct HeaderDeserializer<'a> {
    headers: &'a HeaderMap,
}

impl<'a> HeaderDeserializer<'a> {
    fn collect_all(&self) -> Result<Vec<(String, Vec<String>)>, TextDeError> {
        let mut entries: Vec<(String, Vec<String>)> = Vec::new();

        for name in self.headers.keys() {
            let key = name.as_str().to_string();
            let values = collect_header_values(self.headers, name.as_str(), &key)?;
            entries.push((key, values));
        }

        Ok(entries)
    }

    fn collect_struct_fields(
        &self,
        fields: &'static [&'static str],
    ) -> Result<Vec<(String, Vec<String>)>, TextDeError> {
        let mut entries: Vec<(String, Vec<String>)> = Vec::new();

        for &field in fields {
            let mut values = collect_header_values(self.headers, field, field)?;
            if values.is_empty() && field.contains('_') {
                let hyphenated = field.replace('_', "-");
                values = collect_header_values(self.headers, &hyphenated, &hyphenated)?;
            }

            if !values.is_empty() {
                entries.push((field.to_string(), values));
            }
        }

        Ok(entries)
    }
}

fn collect_header_values(
    headers: &HeaderMap,
    lookup_name: &str,
    report_name: &str,
) -> Result<Vec<String>, TextDeError> {
    let mut values = Vec::new();
    for val in headers.get_all(lookup_name) {
        let text = val.to_str().map_err(|_| {
            TextDeError::new(
                BindingSource::Header,
                Some(report_name.to_ascii_lowercase()),
                "invalid_header",
                format!("header '{report_name}' contains non-UTF-8 characters"),
            )
        })?;
        values.push(text.to_string());
    }
    Ok(values)
}

impl<'de, 'a> de::Deserializer<'de> for HeaderDeserializer<'a> {
    type Error = TextDeError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_map(visitor)
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        let entries = self.collect_all()?;
        MultiMapDeserializer {
            source: BindingSource::Header,
            entries: &entries,
        }
        .deserialize_map(visitor)
    }

    fn deserialize_struct<V>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        let entries = self.collect_struct_fields(fields)?;
        MultiMapDeserializer {
            source: BindingSource::Header,
            entries: &entries,
        }
        .deserialize_map(visitor)
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_some(self)
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf seq tuple tuple_struct enum identifier ignored_any
    }
}

struct MultiMapAccess<'a> {
    source: BindingSource,
    entries: &'a [(String, Vec<String>)],
    index: usize,
}

impl<'de, 'a> MapAccess<'de> for MultiMapAccess<'a> {
    type Error = TextDeError;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: DeserializeSeed<'de>,
    {
        let Some((key, _)) = self.entries.get(self.index) else {
            return Ok(None);
        };
        seed.deserialize(key.as_str().into_deserializer()).map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let (key, values) = &self.entries[self.index];
        self.index += 1;

        seed.deserialize(MultiValueDeserializer {
            source: self.source,
            key: key.as_str(),
            values: values.as_slice(),
        })
        .map_err(|err| err.with_default_path(key))
    }
}

struct MultiValueDeserializer<'a> {
    source: BindingSource,
    key: &'a str,
    values: &'a [String],
}

impl<'a> MultiValueDeserializer<'a> {
    fn last_scalar(&self) -> ScalarDeserializer<'a> {
        let val = self.values.last().map(String::as_str).unwrap_or("");
        ScalarDeserializer {
            source: self.source,
            key: self.key,
            value: val,
        }
    }
}

macro_rules! forward_multi_scalar {
    ($method:ident) => {
        fn $method<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            self.last_scalar().$method(visitor)
        }
    };
}

impl<'de, 'a> de::Deserializer<'de> for MultiValueDeserializer<'a> {
    type Error = TextDeError;

    forward_multi_scalar!(deserialize_any);
    forward_multi_scalar!(deserialize_bool);
    forward_multi_scalar!(deserialize_i8);
    forward_multi_scalar!(deserialize_i16);
    forward_multi_scalar!(deserialize_i32);
    forward_multi_scalar!(deserialize_i64);
    forward_multi_scalar!(deserialize_i128);
    forward_multi_scalar!(deserialize_u8);
    forward_multi_scalar!(deserialize_u16);
    forward_multi_scalar!(deserialize_u32);
    forward_multi_scalar!(deserialize_u64);
    forward_multi_scalar!(deserialize_u128);
    forward_multi_scalar!(deserialize_f32);
    forward_multi_scalar!(deserialize_f64);
    forward_multi_scalar!(deserialize_char);
    forward_multi_scalar!(deserialize_str);
    forward_multi_scalar!(deserialize_string);
    forward_multi_scalar!(deserialize_bytes);
    forward_multi_scalar!(deserialize_byte_buf);
    forward_multi_scalar!(deserialize_identifier);
    forward_multi_scalar!(deserialize_ignored_any);

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        if self.values.is_empty() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.last_scalar().deserialize_enum(name, variants, visitor)
    }

    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_seq(ValueSliceSeq {
            source: self.source,
            key: self.key,
            values: self.values,
            index: 0,
        })
    }

    fn deserialize_tuple<V>(self, _len: usize, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.last_scalar().deserialize_map(visitor)
    }

    fn deserialize_struct<V>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.last_scalar().deserialize_struct(name, fields, visitor)
    }
}

struct ValueSliceSeq<'a> {
    source: BindingSource,
    key: &'a str,
    values: &'a [String],
    index: usize,
}

impl<'de, 'a> SeqAccess<'de> for ValueSliceSeq<'a> {
    type Error = TextDeError;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        let Some(value) = self.values.get(self.index) else {
            return Ok(None);
        };
        self.index += 1;

        seed.deserialize(ScalarDeserializer {
            source: self.source,
            key: self.key,
            value: value.as_str(),
        })
        .map(Some)
        .map_err(|err| err.with_default_path(self.key))
    }
}

#[derive(Clone, Copy)]
struct ScalarDeserializer<'a> {
    source: BindingSource,
    key: &'a str,
    value: &'a str,
}

impl<'a> ScalarDeserializer<'a> {
    fn parse_error(&self, expected: &str) -> TextDeError {
        TextDeError::new(
            self.source,
            Some(self.key.to_string()),
            "invalid_type",
            format!(
                "invalid {} parameter '{}': expected {}, got {:?}",
                self.source, self.key, expected, self.value
            ),
        )
    }
}

macro_rules! parse_number {
    ($method:ident, $visit:ident, $ty:ty, $label:expr) => {
        fn $method<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            let parsed = self
                .value
                .parse::<$ty>()
                .map_err(|_| self.parse_error($label))?;
            visitor.$visit(parsed)
        }
    };
}

impl<'de, 'a> de::Deserializer<'de> for ScalarDeserializer<'a> {
    type Error = TextDeError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_str(self.value)
    }

    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self.value.to_ascii_lowercase().as_str() {
            "true" | "1" => visitor.visit_bool(true),
            "false" | "0" => visitor.visit_bool(false),
            _ => Err(self.parse_error("boolean")),
        }
    }

    parse_number!(deserialize_i8, visit_i8, i8, "i8");
    parse_number!(deserialize_i16, visit_i16, i16, "i16");
    parse_number!(deserialize_i32, visit_i32, i32, "i32");
    parse_number!(deserialize_i64, visit_i64, i64, "i64");
    parse_number!(deserialize_i128, visit_i128, i128, "i128");
    parse_number!(deserialize_u8, visit_u8, u8, "u8");
    parse_number!(deserialize_u16, visit_u16, u16, "u16");
    parse_number!(deserialize_u32, visit_u32, u32, "u32");
    parse_number!(deserialize_u64, visit_u64, u64, "u64");
    parse_number!(deserialize_u128, visit_u128, u128, "u128");
    parse_number!(deserialize_f32, visit_f32, f32, "f32");
    parse_number!(deserialize_f64, visit_f64, f64, "f64");

    fn deserialize_char<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        let mut chars = self.value.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) => visitor.visit_char(ch),
            _ => Err(self.parse_error("single character")),
        }
    }

    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_str(self.value)
    }

    fn deserialize_string<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_string(self.value.to_string())
    }

    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_bytes(self.value.as_bytes())
    }

    fn deserialize_byte_buf<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_byte_buf(self.value.as_bytes().to_vec())
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_some(self)
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        if self.value.is_empty() {
            visitor.visit_unit()
        } else {
            Err(self.parse_error("empty unit value"))
        }
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor
            .visit_enum(ScalarEnumAccess {
                source: self.source,
                key: self.key,
                value: self.value,
            })
            .map_err(|err| err.with_default_path(self.key))
    }

    fn deserialize_identifier<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_str(self.value)
    }

    fn deserialize_ignored_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        seq tuple tuple_struct map struct
    }
}

struct ScalarEnumAccess<'a> {
    source: BindingSource,
    key: &'a str,
    value: &'a str,
}

impl<'de, 'a> EnumAccess<'de> for ScalarEnumAccess<'a> {
    type Error = TextDeError;
    type Variant = UnitOnlyVariantAccess<'a>;

    fn variant_seed<V>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let val = seed
            .deserialize(self.value.into_deserializer())
            .map_err(|err: TextDeError| err.with_default_path(self.key))?;
        Ok((
            val,
            UnitOnlyVariantAccess {
                source: self.source,
                key: self.key,
            },
        ))
    }
}

struct UnitOnlyVariantAccess<'a> {
    source: BindingSource,
    key: &'a str,
}

impl<'de, 'a> VariantAccess<'de> for UnitOnlyVariantAccess<'a> {
    type Error = TextDeError;

    fn unit_variant(self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn newtype_variant_seed<T>(self, _seed: T) -> Result<T::Value, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        Err(TextDeError::new(
            self.source,
            Some(self.key.to_string()),
            "invalid_type",
            "complex enum variants are not supported in text parameters",
        ))
    }

    fn tuple_variant<V>(self, _len: usize, _visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(TextDeError::new(
            self.source,
            Some(self.key.to_string()),
            "invalid_type",
            "tuple enum variants are not supported in text parameters",
        ))
    }

    fn struct_variant<V>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(TextDeError::new(
            self.source,
            Some(self.key.to_string()),
            "invalid_type",
            "struct enum variants are not supported in text parameters",
        ))
    }
}

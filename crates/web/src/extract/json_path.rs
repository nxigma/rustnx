use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use serde_json::error::Category;

use crate::error::{BindingIssue, BindingSource};

#[derive(Clone, Debug)]
enum Segment {
    Field(String),
    Index(usize),
}

#[derive(Default)]
struct PathTracker {
    segments: Vec<Segment>,
    deepest: Vec<Segment>,
}

impl PathTracker {
    fn push(&mut self, segment: Segment) {
        self.segments.push(segment);
        self.deepest.clone_from(&self.segments);
    }

    fn pop(&mut self) {
        self.segments.pop();
    }

    fn clear_deepest(&mut self) {
        self.deepest.clone_from(&self.segments);
    }

    fn format_path(segments: &[Segment]) -> String {
        if segments.is_empty() {
            return "$".to_string();
        }

        let mut output = String::new();
        for segment in segments {
            match segment {
                Segment::Field(name) => {
                    if !output.is_empty() {
                        output.push('.');
                    }
                    output.push_str(name);
                }
                Segment::Index(index) => {
                    output.push('[');
                    output.push_str(&index.to_string());
                    output.push(']');
                }
            }
        }
        output
    }
}

pub(crate) fn deserialize_json_with_path<T>(bytes: &[u8]) -> Result<T, BindingIssue>
where
    T: DeserializeOwned,
{
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(BindingIssue::new(
            BindingSource::Body,
            "$",
            "invalid_json",
            "request body cannot be empty",
        ));
    }

    // Fast path: plain serde_json for valid bodies. Tracking the path costs an
    // allocation per key and a path clone per field, and the path is only
    // needed to describe an error, so the tracked pass runs only after a failure.
    if let Ok(value) = serde_json::from_slice::<T>(bytes) {
        return Ok(value);
    }

    let tracker = Rc::new(RefCell::new(PathTracker::default()));
    let mut json_de = serde_json::Deserializer::from_slice(bytes);
    let tracked = TrackedDeserializer {
        de: &mut json_de,
        tracker: tracker.clone(),
    };

    match T::deserialize(tracked) {
        Ok(value) => match json_de.end() {
            Ok(()) => Ok(value),
            Err(error) => Err(classify_json_error(&error, &[])),
        },
        Err(error) => {
            let state = tracker.borrow();
            let active = if !state.deepest.is_empty() {
                &state.deepest
            } else {
                &state.segments
            };
            Err(classify_json_error(&error, active))
        }
    }
}

fn classify_json_error(error: &serde_json::Error, segments: &[Segment]) -> BindingIssue {
    let raw_message = strip_line_col(&error.to_string());

    match error.classify() {
        Category::Syntax | Category::Eof | Category::Io => {
            BindingIssue::new(BindingSource::Body, "$", "invalid_json", error.to_string())
        }
        Category::Data => {
            let mut full_segments = segments.to_vec();

            let code = if let Some(field) = extract_backticked(&raw_message, "missing field `") {
                if !matches!(full_segments.last(), Some(Segment::Field(last)) if last == field) {
                    full_segments.push(Segment::Field(field.to_string()));
                }
                "required"
            } else if let Some(field) = extract_backticked(&raw_message, "unknown field `") {
                if !matches!(full_segments.last(), Some(Segment::Field(last)) if last == field) {
                    full_segments.push(Segment::Field(field.to_string()));
                }
                "unknown_key"
            } else if let Some(field) = extract_backticked(&raw_message, "duplicate field `") {
                if !matches!(full_segments.last(), Some(Segment::Field(last)) if last == field) {
                    full_segments.push(Segment::Field(field.to_string()));
                }
                "duplicate_key"
            } else if raw_message.starts_with("unknown variant `") {
                "invalid_enum_value"
            } else if raw_message.starts_with("invalid type:") {
                "invalid_type"
            } else {
                "invalid_value"
            };

            let path = PathTracker::format_path(&full_segments);
            BindingIssue::new(BindingSource::Body, path, code, raw_message)
        }
    }
}

fn extract_backticked<'a>(message: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = message.strip_prefix(prefix)?;
    let end = rest.find('`')?;
    Some(&rest[..end])
}

fn strip_line_col(message: &str) -> String {
    if let Some(idx) = message.rfind(" at line ")
        && message[idx + 9..].contains(" column ")
    {
        return message[..idx].to_string();
    }
    message.to_string()
}

struct TrackedDeserializer<D> {
    de: D,
    tracker: Rc<RefCell<PathTracker>>,
}

macro_rules! forward_deserialize {
    ($method:ident $(, $arg:ident : $ty:ty)*) => {
        fn $method<V>(self $(, $arg: $ty)*, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            self.de.$method($($arg, )* TrackedVisitor {
                visitor,
                tracker: self.tracker,
            })
        }
    };
}

impl<'de, D> de::Deserializer<'de> for TrackedDeserializer<D>
where
    D: de::Deserializer<'de>,
{
    type Error = D::Error;

    forward_deserialize!(deserialize_any);
    forward_deserialize!(deserialize_bool);
    forward_deserialize!(deserialize_i8);
    forward_deserialize!(deserialize_i16);
    forward_deserialize!(deserialize_i32);
    forward_deserialize!(deserialize_i64);
    forward_deserialize!(deserialize_i128);
    forward_deserialize!(deserialize_u8);
    forward_deserialize!(deserialize_u16);
    forward_deserialize!(deserialize_u32);
    forward_deserialize!(deserialize_u64);
    forward_deserialize!(deserialize_u128);
    forward_deserialize!(deserialize_f32);
    forward_deserialize!(deserialize_f64);
    forward_deserialize!(deserialize_char);
    forward_deserialize!(deserialize_str);
    forward_deserialize!(deserialize_string);
    forward_deserialize!(deserialize_bytes);
    forward_deserialize!(deserialize_byte_buf);
    forward_deserialize!(deserialize_option);
    forward_deserialize!(deserialize_unit);
    forward_deserialize!(deserialize_unit_struct, name: &'static str);
    forward_deserialize!(deserialize_newtype_struct, name: &'static str);
    forward_deserialize!(deserialize_seq);
    forward_deserialize!(deserialize_tuple, len: usize);
    forward_deserialize!(deserialize_tuple_struct, name: &'static str, len: usize);
    forward_deserialize!(deserialize_map);
    forward_deserialize!(deserialize_struct, name: &'static str, fields: &'static [&'static str]);
    forward_deserialize!(deserialize_enum, name: &'static str, variants: &'static [&'static str]);
    forward_deserialize!(deserialize_identifier);
    forward_deserialize!(deserialize_ignored_any);

    fn is_human_readable(&self) -> bool {
        self.de.is_human_readable()
    }
}

struct TrackedVisitor<V> {
    visitor: V,
    tracker: Rc<RefCell<PathTracker>>,
}

macro_rules! forward_visit {
    ($method:ident, $ty:ty) => {
        fn $method<E>(self, v: $ty) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            self.visitor.$method(v)
        }
    };
}

impl<'de, V> Visitor<'de> for TrackedVisitor<V>
where
    V: Visitor<'de>,
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.visitor.expecting(formatter)
    }

    forward_visit!(visit_bool, bool);
    forward_visit!(visit_i8, i8);
    forward_visit!(visit_i16, i16);
    forward_visit!(visit_i32, i32);
    forward_visit!(visit_i64, i64);
    forward_visit!(visit_i128, i128);
    forward_visit!(visit_u8, u8);
    forward_visit!(visit_u16, u16);
    forward_visit!(visit_u32, u32);
    forward_visit!(visit_u64, u64);
    forward_visit!(visit_u128, u128);
    forward_visit!(visit_f32, f32);
    forward_visit!(visit_f64, f64);
    forward_visit!(visit_char, char);
    forward_visit!(visit_str, &str);
    forward_visit!(visit_borrowed_str, &'de str);
    forward_visit!(visit_string, String);
    forward_visit!(visit_bytes, &[u8]);
    forward_visit!(visit_borrowed_bytes, &'de [u8]);
    forward_visit!(visit_byte_buf, Vec<u8>);

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visitor.visit_none()
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.visitor.visit_some(TrackedDeserializer {
            de: deserializer,
            tracker: self.tracker,
        })
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visitor.visit_unit()
    }

    fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.visitor.visit_newtype_struct(TrackedDeserializer {
            de: deserializer,
            tracker: self.tracker,
        })
    }

    fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        self.visitor.visit_seq(TrackedSeq {
            seq,
            tracker: self.tracker,
            index: 0,
        })
    }

    fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        self.visitor.visit_map(TrackedMap {
            map,
            tracker: self.tracker,
            has_key: false,
        })
    }

    fn visit_enum<A>(self, data: A) -> Result<Self::Value, A::Error>
    where
        A: EnumAccess<'de>,
    {
        self.visitor.visit_enum(TrackedEnum {
            data,
            tracker: self.tracker,
        })
    }
}

struct TrackedSeq<A> {
    seq: A,
    tracker: Rc<RefCell<PathTracker>>,
    index: usize,
}

impl<'de, A> SeqAccess<'de> for TrackedSeq<A>
where
    A: SeqAccess<'de>,
{
    type Error = A::Error;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        let current = self.index;
        self.index += 1;
        self.tracker.borrow_mut().push(Segment::Index(current));

        let result = self.seq.next_element_seed(TrackedSeed {
            seed,
            tracker: self.tracker.clone(),
        });

        let mut tracker = self.tracker.borrow_mut();
        tracker.pop();
        if result.is_ok() {
            tracker.clear_deepest();
        }
        drop(tracker);

        result
    }

    fn size_hint(&self) -> Option<usize> {
        self.seq.size_hint()
    }
}

struct TrackedMap<A> {
    map: A,
    tracker: Rc<RefCell<PathTracker>>,
    has_key: bool,
}

impl<'de, A> MapAccess<'de> for TrackedMap<A>
where
    A: MapAccess<'de>,
{
    type Error = A::Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: DeserializeSeed<'de>,
    {
        if self.has_key {
            let mut tracker = self.tracker.borrow_mut();
            tracker.pop();
            tracker.clear_deepest();
            self.has_key = false;
        }

        let captured = Rc::new(RefCell::new(None));
        let result = self.map.next_key_seed(KeyCaptureSeed {
            seed,
            captured: captured.clone(),
        })?;

        if result.is_some() {
            let key = captured
                .borrow_mut()
                .take()
                .unwrap_or_else(|| "<key>".to_string());
            self.tracker.borrow_mut().push(Segment::Field(key));
            self.has_key = true;
        }

        Ok(result)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let result = self.map.next_value_seed(TrackedSeed {
            seed,
            tracker: self.tracker.clone(),
        });

        if self.has_key {
            let mut tracker = self.tracker.borrow_mut();
            tracker.pop();
            if result.is_ok() {
                tracker.clear_deepest();
            }
            self.has_key = false;
        }

        result
    }

    fn size_hint(&self) -> Option<usize> {
        self.map.size_hint()
    }
}

struct TrackedSeed<S> {
    seed: S,
    tracker: Rc<RefCell<PathTracker>>,
}

impl<'de, S> DeserializeSeed<'de> for TrackedSeed<S>
where
    S: DeserializeSeed<'de>,
{
    type Value = S::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.seed.deserialize(TrackedDeserializer {
            de: deserializer,
            tracker: self.tracker,
        })
    }
}

struct KeyCaptureSeed<S> {
    seed: S,
    captured: Rc<RefCell<Option<String>>>,
}

impl<'de, S> DeserializeSeed<'de> for KeyCaptureSeed<S>
where
    S: DeserializeSeed<'de>,
{
    type Value = S::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.seed.deserialize(KeyCaptureDeserializer {
            de: deserializer,
            captured: self.captured,
        })
    }
}

struct KeyCaptureDeserializer<D> {
    de: D,
    captured: Rc<RefCell<Option<String>>>,
}

macro_rules! forward_key_deserialize {
    ($method:ident $(, $arg:ident : $ty:ty)*) => {
        fn $method<V>(self $(, $arg: $ty)*, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            self.de.$method($($arg, )* KeyCaptureVisitor {
                visitor,
                captured: self.captured,
            })
        }
    };
}

impl<'de, D> de::Deserializer<'de> for KeyCaptureDeserializer<D>
where
    D: de::Deserializer<'de>,
{
    type Error = D::Error;

    forward_key_deserialize!(deserialize_any);
    forward_key_deserialize!(deserialize_bool);
    forward_key_deserialize!(deserialize_i8);
    forward_key_deserialize!(deserialize_i16);
    forward_key_deserialize!(deserialize_i32);
    forward_key_deserialize!(deserialize_i64);
    forward_key_deserialize!(deserialize_i128);
    forward_key_deserialize!(deserialize_u8);
    forward_key_deserialize!(deserialize_u16);
    forward_key_deserialize!(deserialize_u32);
    forward_key_deserialize!(deserialize_u64);
    forward_key_deserialize!(deserialize_u128);
    forward_key_deserialize!(deserialize_f32);
    forward_key_deserialize!(deserialize_f64);
    forward_key_deserialize!(deserialize_char);
    forward_key_deserialize!(deserialize_str);
    forward_key_deserialize!(deserialize_string);
    forward_key_deserialize!(deserialize_bytes);
    forward_key_deserialize!(deserialize_byte_buf);
    forward_key_deserialize!(deserialize_option);
    forward_key_deserialize!(deserialize_unit);
    forward_key_deserialize!(deserialize_unit_struct, name: &'static str);
    forward_key_deserialize!(deserialize_newtype_struct, name: &'static str);
    forward_key_deserialize!(deserialize_seq);
    forward_key_deserialize!(deserialize_tuple, len: usize);
    forward_key_deserialize!(deserialize_tuple_struct, name: &'static str, len: usize);
    forward_key_deserialize!(deserialize_map);
    forward_key_deserialize!(deserialize_struct, name: &'static str, fields: &'static [&'static str]);
    forward_key_deserialize!(deserialize_enum, name: &'static str, variants: &'static [&'static str]);
    forward_key_deserialize!(deserialize_identifier);
    forward_key_deserialize!(deserialize_ignored_any);

    fn is_human_readable(&self) -> bool {
        self.de.is_human_readable()
    }
}

struct KeyCaptureVisitor<V> {
    visitor: V,
    captured: Rc<RefCell<Option<String>>>,
}

impl<'de, V> Visitor<'de> for KeyCaptureVisitor<V>
where
    V: Visitor<'de>,
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.visitor.expecting(formatter)
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        *self.captured.borrow_mut() = Some(v.to_string());
        self.visitor.visit_str(v)
    }

    fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        *self.captured.borrow_mut() = Some(v.to_string());
        self.visitor.visit_borrowed_str(v)
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        *self.captured.borrow_mut() = Some(v.clone());
        self.visitor.visit_string(v)
    }

    forward_visit!(visit_bool, bool);
    forward_visit!(visit_i8, i8);
    forward_visit!(visit_i16, i16);
    forward_visit!(visit_i32, i32);
    forward_visit!(visit_i64, i64);
    forward_visit!(visit_i128, i128);
    forward_visit!(visit_u8, u8);
    forward_visit!(visit_u16, u16);
    forward_visit!(visit_u32, u32);
    forward_visit!(visit_u64, u64);
    forward_visit!(visit_u128, u128);
    forward_visit!(visit_f32, f32);
    forward_visit!(visit_f64, f64);
    forward_visit!(visit_char, char);
    forward_visit!(visit_bytes, &[u8]);
    forward_visit!(visit_borrowed_bytes, &'de [u8]);
    forward_visit!(visit_byte_buf, Vec<u8>);

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visitor.visit_none()
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.visitor.visit_some(deserializer)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visitor.visit_unit()
    }

    fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.visitor.visit_newtype_struct(KeyCaptureDeserializer {
            de: deserializer,
            captured: self.captured,
        })
    }

    fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        self.visitor.visit_seq(seq)
    }

    fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        self.visitor.visit_map(map)
    }

    fn visit_enum<A>(self, data: A) -> Result<Self::Value, A::Error>
    where
        A: EnumAccess<'de>,
    {
        self.visitor.visit_enum(data)
    }
}

struct TrackedEnum<A> {
    data: A,
    tracker: Rc<RefCell<PathTracker>>,
}

impl<'de, A> EnumAccess<'de> for TrackedEnum<A>
where
    A: EnumAccess<'de>,
{
    type Error = A::Error;
    type Variant = TrackedVariant<A::Variant>;

    fn variant_seed<V>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let (val, variant) = self.data.variant_seed(TrackedSeed {
            seed,
            tracker: self.tracker.clone(),
        })?;
        Ok((
            val,
            TrackedVariant {
                variant,
                tracker: self.tracker,
            },
        ))
    }
}

struct TrackedVariant<V> {
    variant: V,
    tracker: Rc<RefCell<PathTracker>>,
}

impl<'de, V> VariantAccess<'de> for TrackedVariant<V>
where
    V: VariantAccess<'de>,
{
    type Error = V::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.variant.unit_variant()
    }

    fn newtype_variant_seed<T>(self, seed: T) -> Result<T::Value, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        self.variant.newtype_variant_seed(TrackedSeed {
            seed,
            tracker: self.tracker,
        })
    }

    fn tuple_variant<Vis>(self, len: usize, visitor: Vis) -> Result<Vis::Value, Self::Error>
    where
        Vis: Visitor<'de>,
    {
        self.variant.tuple_variant(
            len,
            TrackedVisitor {
                visitor,
                tracker: self.tracker,
            },
        )
    }

    fn struct_variant<Vis>(
        self,
        fields: &'static [&'static str],
        visitor: Vis,
    ) -> Result<Vis::Value, Self::Error>
    where
        Vis: Visitor<'de>,
    {
        self.variant.struct_variant(
            fields,
            TrackedVisitor {
                visitor,
                tracker: self.tracker,
            },
        )
    }
}

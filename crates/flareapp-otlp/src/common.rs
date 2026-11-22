//! Attribute values, and the resource and the instrumentation scope that every
//! OTLP request carries.

use std::borrow::Cow;

use serde::Serialize;

/// The value of an attribute, typed the way OTLP expects.
///
/// In JSON, the type is part of the value: `{"stringValue": "shop"}` or
/// `{"intValue": 42}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum AnyValue {
    /// A text value.
    #[serde(rename = "stringValue")]
    String(String),
    /// `true` or `false`.
    #[serde(rename = "boolValue")]
    Bool(bool),
    /// A whole number.
    #[serde(rename = "intValue")]
    Int(i64),
    /// A decimal number.
    #[serde(rename = "doubleValue")]
    Double(f64),
    /// A list of values.
    #[serde(rename = "arrayValue")]
    Array(ArrayValue),
    /// A list of named values, like a map.
    #[serde(rename = "kvlistValue")]
    Kvlist(KeyValueList),
}

impl AnyValue {
    /// Returns the text of a string value, and `None` for a value of another type.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }
}

/// A list of values.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArrayValue {
    /// The values in the list.
    pub values: Vec<AnyValue>,
}

/// A list of named values, like a map.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyValueList {
    /// The named values in the list.
    pub values: Vec<KeyValue>,
}

/// An attribute: a named value, like `http.route` with the value `/users/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyValue {
    /// The name, like `http.route`.
    pub key: Cow<'static, str>,
    /// The value, like `/users/{id}`.
    pub value: AnyValue,
}

impl KeyValue {
    /// Creates an attribute, like `KeyValue::new("http.response.status_code", 200_i64)`.
    pub fn new<K, V>(key: K, value: V) -> Self
    where
        K: Into<Cow<'static, str>>,
        V: Into<AnyValue>,
    {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// Returns the value of the first attribute in `attributes` whose name is `key`.
/// Returns `None` when no attribute has that name.
///
/// # Examples
///
/// ```
/// use flareapp_otlp::{KeyValue, find_attribute};
///
/// let attributes = [KeyValue::new("http.route", "/users/{id}")];
///
/// let route = find_attribute(&attributes, "http.route").and_then(|value| value.as_str());
/// assert_eq!(route, Some("/users/{id}"));
/// ```
pub fn find_attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a AnyValue> {
    attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .map(|attribute| &attribute.value)
}

/// Describes who sends the data: the service, the process and the machine.
///
/// Every request contains the resource once, for all its records.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    /// The attributes that describe the sender, like `service.name`.
    pub attributes: Vec<KeyValue>,
    /// How many attributes were left out because of limits.
    pub dropped_attributes_count: u32,
}

impl Resource {
    /// Creates a resource with the given attributes and no dropped attributes.
    pub const fn new(attributes: Vec<KeyValue>) -> Self {
        Self {
            attributes,
            dropped_attributes_count: 0,
        }
    }
}

/// Describes which library recorded the data.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentationScope {
    /// The name of the library.
    pub name: Cow<'static, str>,
    /// The version of the library. Flare requires a value.
    pub version: Cow<'static, str>,
    /// Extra attributes about the library.
    pub attributes: Vec<KeyValue>,
    /// How many attributes were left out because of limits.
    pub dropped_attributes_count: u32,
}

impl InstrumentationScope {
    /// Creates a scope with a name and a version, and no attributes.
    pub fn new<N, V>(name: N, version: V) -> Self
    where
        N: Into<Cow<'static, str>>,
        V: Into<Cow<'static, str>>,
    {
        Self {
            name: name.into(),
            version: version.into(),
            attributes: Vec::new(),
            dropped_attributes_count: 0,
        }
    }
}

impl From<&str> for AnyValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for AnyValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<bool> for AnyValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for AnyValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u64> for AnyValue {
    /// Numbers above `i64::MAX` do not fit an OTLP integer, so they are sent as
    /// strings.
    fn from(value: u64) -> Self {
        i64::try_from(value).map_or_else(|_| Self::String(value.to_string()), Self::Int)
    }
}

impl From<f64> for AnyValue {
    /// `NaN` and infinity cannot be written in JSON, so they are sent as strings.
    fn from(value: f64) -> Self {
        if value.is_finite() {
            Self::Double(value)
        } else {
            Self::String(value.to_string())
        }
    }
}

impl<T: Into<AnyValue>> From<Vec<T>> for AnyValue {
    fn from(values: Vec<T>) -> Self {
        Self::Array(ArrayValue {
            values: values.into_iter().map(Into::into).collect(),
        })
    }
}

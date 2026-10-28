//! Reads the fields of `tracing` events and spans into typed attributes.

use std::borrow::Cow;
use std::error::Error;
use std::fmt;

use flareapp_core::{Level as FlareLevel, u64_field};
use flareapp_otlp::{AnyValue, KeyValue, Severity};
use tracing::Level;
use tracing::field::{Field, Visit};

/// The fields of an event or a span: the `message` field, and all others as typed
/// attributes.
#[derive(Debug, Default)]
pub(crate) struct Fields {
    pub(crate) message: Option<String>,
    pub(crate) values: Vec<KeyValue>,
}

impl Fields {
    fn push(&mut self, field: &Field, value: AnyValue) {
        if field.name() == "message" {
            self.message = Some(match value {
                AnyValue::String(text) => text,
                other => format!("{other:?}"),
            });
        } else {
            self.values.push(KeyValue::new(field.name(), value));
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, AnyValue::String(value.to_owned()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, AnyValue::Int(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        let attribute = u64_field(Cow::Borrowed(field.name()), value);
        self.push(field, attribute.value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field, AnyValue::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, AnyValue::Bool(value));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn Error + 'static)) {
        self.push(field, AnyValue::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.push(field, AnyValue::String(format!("{value:?}")));
    }
}

pub(crate) fn severity(level: Level) -> Severity {
    match level {
        Level::TRACE => Severity::Trace,
        Level::DEBUG => Severity::Debug,
        Level::INFO => Severity::Info,
        Level::WARN => Severity::Warn,
        Level::ERROR => Severity::Error,
    }
}

/// Flare has no trace level, so TRACE becomes debug.
pub(crate) fn flare_level(level: Level) -> FlareLevel {
    match level {
        Level::TRACE | Level::DEBUG => FlareLevel::Debug,
        Level::INFO => FlareLevel::Info,
        Level::WARN => FlareLevel::Warning,
        Level::ERROR => FlareLevel::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_levels() {
        assert_eq!(severity(Level::TRACE), Severity::Trace);
        assert_eq!(severity(Level::ERROR), Severity::Error);
        assert_eq!(flare_level(Level::TRACE), FlareLevel::Debug);
        assert_eq!(flare_level(Level::WARN), FlareLevel::Warning);
    }
}

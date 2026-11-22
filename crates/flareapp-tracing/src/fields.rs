//! Reads the fields of `tracing` events and spans into typed attributes.

use std::error::Error;
use std::fmt;

use tracing::Level;
use tracing::field::{Field, Visit};

use flareapp_core::LoggedError;
use flareapp_otlp::{AnyValue, KeyValue, Severity, find_attribute};

/// The name of the field that holds the error of an event, like
/// `error!(error = &e as &dyn Error, "request failed")`. `#[instrument(err)]`
/// uses this field too.
pub(crate) const ERROR_FIELD: &str = "error";

/// The fields of an event or a span: the `message` field, and all others as typed
/// attributes.
#[derive(Debug, Default)]
pub(crate) struct Fields {
    pub(crate) message: Option<String>,
    pub(crate) values: Vec<KeyValue>,
    /// A copy of the error in the [`ERROR_FIELD`], when [`Fields::with_error`]
    /// asked for it. Copying costs time, so only error reports ask.
    pub(crate) error: Option<LoggedError>,
    copy_error: bool,
}

impl Fields {
    /// Creates fields that also copy the error in the [`ERROR_FIELD`], for an
    /// error report.
    pub(crate) fn with_error() -> Self {
        Self {
            copy_error: true,
            ..Self::default()
        }
    }

    /// Returns the text of the [`ERROR_FIELD`], when it has text.
    pub(crate) fn error_text(&self) -> Option<&str> {
        find_attribute(&self.values, ERROR_FIELD)?.as_str()
    }

    /// Stores the value as the message when the field is `message`, and as an
    /// attribute otherwise. A message is text, so it uses the plain `Display` form of
    /// the value. For text that is already a `String`, use [`Fields::push_text`].
    fn push<V: fmt::Display + Into<AnyValue>>(&mut self, field: &Field, value: V) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.values.push(KeyValue::new(field.name(), value));
        }
    }

    /// Stores text like [`Fields::push`] does, but moves the `String` instead of
    /// copying it.
    fn push_text(&mut self, field: &Field, text: String) {
        if field.name() == "message" {
            self.message = Some(text);
        } else {
            self.values.push(KeyValue::new(field.name(), text));
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field, value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, value);
    }

    fn record_error(&mut self, field: &Field, value: &(dyn Error + 'static)) {
        if self.copy_error && field.name() == ERROR_FIELD {
            self.error = Some(LoggedError::new(value));
        }
        self.push_text(field, value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.push_text(field, format!("{value:?}"));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_levels() {
        assert_eq!(severity(Level::TRACE), Severity::Trace);
        assert_eq!(severity(Level::ERROR), Severity::Error);
    }
}

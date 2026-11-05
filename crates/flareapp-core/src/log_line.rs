//! One log line from a logging integration, and what Flare makes of it: an OTLP
//! log record, a breadcrumb, or an error report.
//!
//! The `tracing` and `log` integrations both turn their log lines into a
//! [`LogLine`], so the conversion lives in one place.

use std::collections::BTreeMap;
use std::panic::Location;
use std::thread;

use serde_json::Value;

use flareapp_otlp::{KeyValue, LogRecord, Severity};

use crate::level::Level;
use crate::report::{Frame, Report, to_json};
use crate::scope::add_log_breadcrumb;

/// A log line, in the shape every logging integration can produce.
#[derive(Debug, Clone, PartialEq)]
pub struct LogLine {
    /// The message, like `order placed`.
    pub message: String,
    /// The severity. Flare's [`Level`] is derived from it.
    pub severity: Severity,
    /// The structured fields of the line, like `order_id = 7`.
    pub fields: Vec<KeyValue>,
    /// The source file that wrote the line, when known.
    pub file: Option<String>,
    /// The line number in the source file, when known.
    pub line: Option<u32>,
}

impl LogLine {
    /// Returns the line's level, in Flare's levels.
    pub fn level(&self) -> Level {
        self.severity.into()
    }

    /// Turns the line into an OTLP log record, with the source location and the
    /// thread name as attributes.
    pub fn to_log_record(&self) -> LogRecord {
        let mut record = LogRecord::new(self.severity, self.message.clone());
        record.attributes.clone_from(&self.fields);

        if let Some(file) = &self.file {
            record
                .attributes
                .push(KeyValue::new("code.file.path", file.clone()));
        }
        if let Some(line) = self.line {
            record
                .attributes
                .push(KeyValue::new("code.line.number", i64::from(line)));
        }
        if let Some(name) = thread::current().name() {
            record
                .attributes
                .push(KeyValue::new("thread.name", name.to_owned()));
        }

        record
    }

    /// Records the line as a breadcrumb in the current scope.
    pub fn record_breadcrumb(self) {
        let context = self.context();
        let level = self.level();
        add_log_breadcrumb(self.message, level, context);
    }

    /// Turns the line into an error report, like [`Report::from_message`]. The
    /// fields go into the report's context under `log`, and the source location
    /// becomes its only frame.
    pub fn to_report(&self) -> Report {
        let mut report =
            Report::from_message(self.message.clone(), self.level(), Location::caller());

        // Flare needs at least one frame, also when the source file is unknown.
        report.set_location(Frame {
            file: self.file.clone().unwrap_or_else(|| "<unknown>".to_owned()),
            line_number: self.line.unwrap_or(0),
            column_number: None,
            method: None,
            class: None,
            is_application_frame: self.file.is_some(),
        });

        if !self.fields.is_empty() {
            report.set_context("log", Value::Object(self.context().into_iter().collect()));
        }

        report
    }

    fn context(&self) -> BTreeMap<String, Value> {
        self.fields
            .iter()
            .map(|field| (field.key.to_string(), to_json(&field.value)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use flareapp_otlp::AnyValue;

    use super::*;

    fn line() -> LogLine {
        LogLine {
            message: "payment declined".to_owned(),
            severity: Severity::Warn,
            fields: vec![KeyValue::new("order_id", 7_i64)],
            file: Some("src/checkout.rs".to_owned()),
            line: Some(42),
        }
    }

    fn attribute<'a>(record: &'a LogRecord, key: &str) -> Option<&'a AnyValue> {
        record
            .attributes
            .iter()
            .find(|attribute| attribute.key == key)
            .map(|attribute| &attribute.value)
    }

    #[test]
    fn log_records_have_the_fields_and_the_location() {
        let record = line().to_log_record();

        assert_eq!(record.severity_number, Severity::Warn);
        assert_eq!(record.body, AnyValue::String("payment declined".to_owned()));
        assert_eq!(attribute(&record, "order_id"), Some(&AnyValue::Int(7)));
        assert_eq!(
            attribute(&record, "code.file.path"),
            Some(&AnyValue::String("src/checkout.rs".to_owned()))
        );
        assert_eq!(
            attribute(&record, "code.line.number"),
            Some(&AnyValue::Int(42))
        );
    }

    #[test]
    fn reports_use_the_log_location_and_fields() {
        let mut report = line().to_report();
        report.resolve_frames();
        let resource = flareapp_otlp::Resource {
            attributes: Vec::new(),
            dropped_attributes_count: 0,
        };

        let body = crate::report::encode_report(&report, &resource).unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(json["exceptionClass"], "Log");
        assert_eq!(json["message"], "payment declined");
        assert_eq!(json["level"], "warning");
        assert_eq!(json["stacktrace"][0]["file"], "src/checkout.rs");
        assert_eq!(json["stacktrace"][0]["lineNumber"], 42);
        assert_eq!(
            json["attributes"]["context.custom"]["log"],
            json!({ "order_id": 7 })
        );
    }

    #[test]
    fn reports_without_a_file_have_no_application_frame() {
        let mut line = line();
        line.file = None;

        let mut report = line.to_report();
        report.resolve_frames();
        let resource = flareapp_otlp::Resource {
            attributes: Vec::new(),
            dropped_attributes_count: 0,
        };
        let body = crate::report::encode_report(&report, &resource).unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(json["stacktrace"][0]["isApplicationFrame"], false);
    }
}

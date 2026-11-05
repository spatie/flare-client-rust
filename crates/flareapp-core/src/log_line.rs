//! One log line from a logging integration, and what Flare makes of it: an OTLP
//! log record, a breadcrumb, or an error report.
//!
//! The `tracing` and `log` integrations both turn their log lines into a
//! [`LogLine`], so the conversion lives in one place.

use std::collections::BTreeMap;
use std::panic::Location;
use std::thread;

use serde_json::Value;

use flareapp_otlp::{KeyValue, LogRecord, Severity, SpanId, TraceId};

use crate::client::Client;
use crate::level::Level;
use crate::report::{Frame, Report, to_json};
use crate::scope::add_log_breadcrumb;

/// The trace and span a log line belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceContext {
    /// The trace the line happened in.
    pub trace_id: TraceId,
    /// The span the line happened in.
    pub span_id: SpanId,
    /// Whether the trace is sampled.
    pub sampled: bool,
}

/// Where [`LogLine::send`] delivers a line.
#[derive(Debug, Clone, Copy, Default)]
pub struct Targets {
    /// Send the line to Flare as an OTLP log record.
    pub log: bool,
    /// Send the line as an error report.
    pub report: bool,
    /// Keep the line as a breadcrumb in the current scope.
    pub breadcrumb: bool,
}

impl Targets {
    /// Returns `true` when at least one target is on.
    pub fn any(self) -> bool {
        self.log || self.report || self.breadcrumb
    }
}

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
    /// The trace and span the line happened in, when there is one.
    pub trace: Option<TraceContext>,
}

impl LogLine {
    /// Returns the line's level, in Flare's levels.
    pub fn level(&self) -> Level {
        self.severity.into()
    }

    /// Delivers the line to the given `targets`.
    ///
    /// The report goes first, so its timeline shows what happened before this
    /// line, and not the line itself.
    pub fn send(self, client: &Client, targets: Targets) {
        if targets.log {
            client.send_log(self.to_log_record());
        }
        if targets.report {
            client.send_report(self.to_report());
        }
        if targets.breadcrumb {
            self.record_breadcrumb();
        }
    }

    /// Turns the line into an OTLP log record, with the trace context, the source
    /// location and the thread name.
    pub fn to_log_record(&self) -> LogRecord {
        let mut record = LogRecord::new(self.severity, self.message.clone());
        record.attributes.clone_from(&self.fields);

        if let Some(trace) = self.trace {
            record.trace_id = Some(trace.trace_id);
            record.span_id = Some(trace.span_id);
            record.flags = u32::from(trace.sampled);
        }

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

    use flareapp_otlp::{AnyValue, Resource};

    use super::*;
    use crate::report::encode_report;
    use crate::test_support::attribute;

    fn line() -> LogLine {
        LogLine {
            message: "payment declined".to_owned(),
            severity: Severity::Warn,
            fields: vec![KeyValue::new("order_id", 7_i64)],
            file: Some("src/checkout.rs".to_owned()),
            line: Some(42),
            trace: None,
        }
    }

    /// Turns the line into an error report, and returns the JSON Flare would get.
    fn report_json(line: &LogLine) -> Value {
        let mut report = line.to_report();
        report.resolve_frames();
        let resource = Resource {
            attributes: Vec::new(),
            dropped_attributes_count: 0,
        };

        let body = encode_report(&report, &resource).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn log_records_have_the_message_and_severity() {
        let record = line().to_log_record();

        assert_eq!(record.severity_number, Severity::Warn);
        assert_eq!(record.body, "payment declined");
    }

    #[test]
    fn log_records_have_the_fields() {
        let record = line().to_log_record();

        assert_eq!(
            attribute(&record.attributes, "order_id"),
            Some(&AnyValue::Int(7))
        );
    }

    #[test]
    fn log_records_have_the_source_location() {
        let record = line().to_log_record();

        assert_eq!(
            attribute(&record.attributes, "code.file.path"),
            Some(&AnyValue::String("src/checkout.rs".to_owned()))
        );
        assert_eq!(
            attribute(&record.attributes, "code.line.number"),
            Some(&AnyValue::Int(42))
        );
    }

    #[test]
    fn log_records_have_the_trace_context() {
        let mut line = line();
        line.trace = Some(TraceContext {
            trace_id: TraceId::random(),
            span_id: SpanId::random(),
            sampled: true,
        });

        let record = line.to_log_record();

        assert_eq!(record.trace_id, line.trace.map(|trace| trace.trace_id));
        assert_eq!(record.span_id, line.trace.map(|trace| trace.span_id));
        assert_eq!(record.flags, 1);
    }

    #[test]
    fn reports_have_the_message_and_level() {
        let json = report_json(&line());

        assert_eq!(json["exceptionClass"], "Log");
        assert_eq!(json["message"], "payment declined");
        assert_eq!(json["level"], "warning");
    }

    #[test]
    fn reports_use_the_log_location_as_their_frame() {
        let json = report_json(&line());

        assert_eq!(json["stacktrace"][0]["file"], "src/checkout.rs");
        assert_eq!(json["stacktrace"][0]["lineNumber"], 42);
    }

    #[test]
    fn reports_have_the_fields_as_context() {
        let json = report_json(&line());

        assert_eq!(
            json["attributes"]["context.custom"]["log"],
            json!({ "order_id": 7 })
        );
    }

    #[test]
    fn reports_without_a_file_have_no_application_frame() {
        let mut line = line();
        line.file = None;

        let json = report_json(&line);

        assert_eq!(json["stacktrace"][0]["isApplicationFrame"], false);
    }
}

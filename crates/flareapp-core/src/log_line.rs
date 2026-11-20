//! One log line from a logging integration, and what Flare makes of it: an OTLP
//! log record, a breadcrumb, or an error report.
//!
//! The `tracing` and `log` integrations both turn their log lines into a
//! [`LogLine`], so the conversion lives in one place.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::mem;
use std::panic::Location;
use std::thread;

use serde_json::Value;

use flareapp_otlp::{KeyValue, LogRecord, Severity, SpanId, TraceId};

use crate::client::Client;
use crate::entry_point::EntryPoint;
use crate::level::Level;
use crate::report::{Frame, Report, to_json};
use crate::scope::{add_log_breadcrumb, scope_entry_points};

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
#[non_exhaustive]
pub struct LogLine {
    /// The `tracing` or `log` target that wrote the line, like `my_app::billing`.
    /// It is the module path, unless the code sets another target. Flare shows it
    /// as the target of the log.
    pub target: Cow<'static, str>,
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
    /// The entry point of the closest `tracing` span around the line that
    /// describes one, like the `server` span of a request.
    pub entry_point: Option<EntryPoint>,
}

impl LogLine {
    /// Creates a line with a target, a message and a severity. The other fields
    /// start empty, and integrations can set them afterwards.
    pub fn new<T, M>(target: T, message: M, severity: Severity) -> Self
    where
        T: Into<Cow<'static, str>>,
        M: Into<String>,
    {
        Self {
            target: target.into(),
            message: message.into(),
            severity,
            fields: Vec::new(),
            file: None,
            line: None,
            trace: None,
            entry_point: None,
        }
    }

    /// Returns the line's level, in Flare's levels.
    pub fn level(&self) -> Level {
        self.severity.into()
    }

    /// Delivers the line to the given `targets`.
    ///
    /// The report goes first, so its timeline shows what happened before this
    /// line, and not the line itself.
    pub fn send(mut self, client: &Client, targets: Targets) {
        if targets.log {
            let record = self.to_log_record();
            // Only the log record needs the target, so it can move out of the line.
            client.send_log(mem::take(&mut self.target), record);
        }
        if targets.report {
            client.send_report(self.to_report());
        }
        if targets.breadcrumb {
            self.record_breadcrumb();
        }
    }

    /// Turns the line into an OTLP log record, with the trace context, the source
    /// location, the thread name and the entry point of the work.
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
        // Flare lists a log under the handler of its entry point, like the route
        // `GET /users/{id}`.
        let scope = scope_entry_points();
        let entry_point = EntryPoint::pick(
            scope.nested,
            self.entry_point.as_ref().map(Cow::Borrowed),
            scope.global,
        );
        record.attributes.extend(
            entry_point
                .attributes()
                .into_iter()
                .map(|(key, value)| KeyValue::new(key, value)),
        );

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
            instruction_addr: None,
        });

        if !self.fields.is_empty() {
            report.set_context("log", Value::Object(self.context().into_iter().collect()));
        }
        report.set_span_entry_point(self.entry_point.clone());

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

    use tracing_subscriber::Registry;
    use tracing_subscriber::registry::LookupSpan;

    use flareapp_otlp::{AnyValue, Resource};

    use super::*;
    use crate::entry_point::SpanEntryPoint;
    use crate::report::encode_report;
    use crate::scope::with_scope;
    use crate::test_support::{attribute, serial};

    fn line() -> LogLine {
        let mut line = LogLine::new("shop::checkout", "payment declined", Severity::Warn);
        line.fields = vec![KeyValue::new("order_id", 7_i64)];
        line.file = Some("src/checkout.rs".to_owned());
        line.line = Some(42);

        line
    }

    /// Turns the line into an error report, and returns the JSON Flare would get.
    fn report_json(line: &LogLine) -> Value {
        let mut report = line.to_report();
        report.resolve_entry_point();
        report.resolve_frames();
        let resource = Resource::new(Vec::new());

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

    fn log_record_in_a_web_scope() -> LogRecord {
        let entry_point =
            EntryPoint::web("https://shop.test/users/7").handler_identifier("GET /users/{id}");

        with_scope(
            |scope| scope.set_entry_point(entry_point),
            || line().to_log_record(),
        )
    }

    #[test]
    fn log_records_have_the_entry_point_type_of_the_scope() {
        let record = log_record_in_a_web_scope();

        assert_eq!(
            attribute(&record.attributes, "flare.entry_point.type"),
            Some(&AnyValue::String("web".to_owned()))
        );
    }

    #[test]
    fn log_records_have_the_handler_identifier_of_the_scope() {
        let record = log_record_in_a_web_scope();

        assert_eq!(
            attribute(&record.attributes, "flare.entry_point.handler.identifier"),
            Some(&AnyValue::String("GET /users/{id}".to_owned()))
        );
    }

    #[test]
    fn log_records_have_the_entry_point_of_their_span() {
        let mut line = line();
        line.entry_point = Some(EntryPoint::queue("send-invoice"));

        let record = line.to_log_record();

        assert_eq!(
            attribute(&record.attributes, "flare.entry_point.type"),
            Some(&AnyValue::String("queue".to_owned()))
        );
    }

    #[test]
    fn log_records_outside_any_work_are_commands() {
        let _serial = serial();
        let record = line().to_log_record();

        assert_eq!(
            attribute(&record.attributes, "flare.entry_point.type"),
            Some(&AnyValue::String("cli".to_owned()))
        );
    }

    #[test]
    fn log_records_outside_any_work_are_rust_binaries() {
        let _serial = serial();
        let record = line().to_log_record();

        assert_eq!(
            attribute(&record.attributes, "flare.entry_point.handler.type"),
            Some(&AnyValue::String("rust_binary".to_owned()))
        );
    }

    #[test]
    fn reports_from_log_lines_get_the_entry_point_of_their_span() {
        let mut line = line();
        line.entry_point = Some(EntryPoint::queue("send-invoice"));

        let json = report_json(&line);

        assert_eq!(json["attributes"]["flare.entry_point.type"], "queue");
    }

    /// Runs `work` inside a span that has a queue `SpanEntryPoint`, with a
    /// registry subscriber.
    fn in_queue_span<R>(work: impl FnOnce() -> R) -> R {
        tracing::subscriber::with_default(tracing_subscriber::registry(), || {
            let span = tracing::info_span!("job");
            span.with_subscriber(|(id, dispatch)| {
                let registry = dispatch.downcast_ref::<Registry>().unwrap();
                let span = registry.span(id).unwrap();
                span.extensions_mut()
                    .insert(SpanEntryPoint(EntryPoint::queue("send-invoice")));
            });
            let _entered = span.enter();
            work()
        })
    }

    #[test]
    fn reports_from_log_lines_without_a_span_entry_point_ignore_the_current_span() {
        let _serial = serial();

        let json = in_queue_span(|| report_json(&line()));

        assert_eq!(json["attributes"]["flare.entry_point.type"], "cli");
    }

    #[test]
    fn reports_that_never_looked_for_a_span_use_the_current_span() {
        let _serial = serial();

        let entry_point = in_queue_span(|| {
            let mut report = Report::from_message("x".to_owned(), Level::Error, Location::caller());
            report.resolve_entry_point();
            report.entry_point
        });

        assert_eq!(entry_point, Some(EntryPoint::queue("send-invoice")));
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

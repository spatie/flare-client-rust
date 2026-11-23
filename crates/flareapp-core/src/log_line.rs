//! One log line from a logging integration, and what the Flare client makes of
//! it: an OTLP log record, a breadcrumb, or an error report.
//!
//! The `tracing` and `log` integrations both turn their log lines into a
//! [`LogLine`], so the conversion lives in one place.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Error;
use std::iter;
use std::mem;
use std::panic::Location;
use std::path::Path;
use std::thread;

use serde_json::{Value, json};

use flareapp_otlp::{KeyValue, LogRecord, Severity, SpanId, TraceId};

use crate::client::Client;
use crate::entry_point::{EntryPoint, resolve_entry_point};
use crate::level::Level;
use crate::report::{
    FALLBACK_EXCEPTION_CLASS, Frame, Report, erased_exception_class, fields_to_json,
};
use crate::scope::{add_log_breadcrumb, has_nested_entry_point};
use crate::source_path::is_application_file;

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

/// An error that a log line carries, like the `error` field of a `tracing` event.
///
/// A logging integration only borrows the error while it reads the line, so the
/// line keeps a copy of what an error report needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedError {
    /// The exception class. A `&dyn Error` has no type name, so this is the name
    /// that [`erased_exception_class`] reads from the `Debug` output, like
    /// `RowNotFound` or `reqwest::Error`.
    class: String,
    /// The `Display` output of the error.
    message: String,
    /// The class and message of each error in the [`Error::source`] chain, the
    /// direct cause first.
    sources: Vec<(String, String)>,
}

impl LoggedError {
    /// Copies the class, the message and the causes of `error`.
    pub fn new(error: &(dyn Error + 'static)) -> Self {
        let sources = iter::successors(error.source(), |&source| source.source())
            .map(|source| (logged_class(source), source.to_string()))
            .collect();

        Self {
            class: logged_class(error),
            message: error.to_string(),
            sources,
        }
    }

    /// Returns a report of the error: its class and its message, and its causes
    /// in the `error` context. The location of the report is a placeholder.
    fn to_report(&self) -> Report {
        let mut report = Report::new(self.class.clone(), self.message.clone(), Location::caller());
        if !self.sources.is_empty() {
            report.set_context("error", json!({ "sources": self.sources_json() }));
        }

        report
    }

    /// Returns the causes as JSON, for the context of a report.
    fn sources_json(&self) -> Value {
        self.sources
            .iter()
            .map(|(class, message)| json!({ "class": class, "message": message }))
            .collect()
    }
}

/// Returns the exception class of an error behind a `&dyn Error`, or a fallback
/// when its `Debug` output has no name.
fn logged_class(error: &(dyn Error + 'static)) -> String {
    erased_exception_class(error).unwrap_or_else(|| FALLBACK_EXCEPTION_CLASS.to_owned())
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
    /// The entry point of the closest `tracing` span around the line that has an
    /// entry point, like the `server` span of a request. `None` means that no
    /// span around the line has one.
    ///
    /// Integrations must set this field when they send the line as a log record
    /// or as a report. The log record and the report do not search the spans
    /// again, because the current span can differ from the span of the line, for
    /// example for an event with `parent: None`. An integration can leave this
    /// field `None` when a nested scope has an entry point, because that entry
    /// point wins over every span. [`LogLine::search_entry_point`] sets this field
    /// and skips the search in that case.
    pub entry_point: Option<EntryPoint>,
    /// The error the line logs, like the `error` field of a `tracing` event. When
    /// the line is sent as an error report, the report shows this error instead of
    /// the message.
    pub error: Option<LoggedError>,
}

impl LogLine {
    /// Creates a line with a target, a message and a severity. The other fields
    /// start empty, and integrations set them afterwards. For a log record or a
    /// report, integrations must also set [`LogLine::entry_point`].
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
            error: None,
        }
    }

    /// Sets [`LogLine::entry_point`] to the result of `search_spans`, which finds
    /// the entry point of the closest `tracing` span around the line. Does not
    /// run `search_spans` when a nested scope has an entry point, because that
    /// entry point wins over every span.
    ///
    /// Integrations call this function on the thread that made the line, for a
    /// line that they send as a log record or as a report.
    pub fn search_entry_point<F>(&mut self, search_spans: F)
    where
        F: FnOnce() -> Option<EntryPoint>,
    {
        if !has_nested_entry_point() {
            self.entry_point = search_spans();
        }
    }

    /// Returns the level of the line, as a Flare [`Level`].
    pub fn level(&self) -> Level {
        self.severity.into()
    }

    /// Delivers the line to the given `targets`.
    ///
    /// This function sends the report before it records the breadcrumb. That way,
    /// the timeline of the report shows what happened before this line, and not
    /// this line itself. The log record comes last, because it takes the message
    /// and the fields of the line instead of a copy.
    pub fn send(mut self, client: &Client, targets: Targets) {
        if targets.report {
            client.send_report(self.to_report(client.app_crates()));
        }
        if targets.breadcrumb {
            let (message, fields) = if targets.log {
                (self.message.clone(), self.fields.clone())
            } else {
                (mem::take(&mut self.message), mem::take(&mut self.fields))
            };
            add_log_breadcrumb(message, self.level(), fields);
        }
        if targets.log {
            // Only the log record needs the target, so it can move out of the line.
            let target = mem::take(&mut self.target);
            client.send_log(target, self.into_log_record());
        }
    }

    /// Turns the line into an OTLP log record, with the trace context, the source
    /// location, the thread name and the entry point of the work.
    pub fn to_log_record(&self) -> LogRecord {
        self.clone().into_log_record()
    }

    /// Turns the line into an OTLP log record, like [`LogLine::to_log_record`].
    /// This function moves the message, the fields, the file and the entry point
    /// into the record instead of copying them.
    fn into_log_record(self) -> LogRecord {
        let mut record = LogRecord::new(self.severity, self.message);
        record.attributes = self.fields;

        if let Some(trace) = self.trace {
            record.trace_id = Some(trace.trace_id);
            record.span_id = Some(trace.span_id);
            record.flags = u32::from(trace.sampled);
        }

        if let Some(file) = self.file {
            record
                .attributes
                .push(KeyValue::new("code.file.path", file));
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
        record.attributes.extend(
            resolve_entry_point(|| self.entry_point)
                .into_attributes()
                .into_iter()
                .map(|(key, value)| KeyValue::new(key, value)),
        );

        record
    }

    /// Records the line as a breadcrumb in the current scope.
    pub fn record_breadcrumb(self) {
        let level = self.level();
        add_log_breadcrumb(self.message, level, self.fields);
    }

    /// Turns the line into an error report. The fields go into the report's context
    /// under `log`, and the source location becomes its only frame.
    ///
    /// A line with an [`error`](LogLine::error) reports that error: its class and
    /// message. The message of the line goes into the `log` context, unless the
    /// message is empty or the same as the message of the error. The causes of the
    /// error go into the `error` context. Flare drops causes without frames, and
    /// Rust causes have none. A line without an error is reported like
    /// [`Report::from_message`].
    ///
    /// The report does not search the spans for an entry point. It uses
    /// [`LogLine::entry_point`].
    ///
    /// `app_crates` are the dependencies that count as application code. Pass
    /// [`Client::app_crates`].
    pub(crate) fn to_report(&self, app_crates: &[String]) -> Report {
        // `Location::caller()` is only a placeholder. `set_location` replaces it
        // with the place that wrote the line.
        let mut report = match &self.error {
            Some(error) => error.to_report(),
            None => Report::from_message(self.message.clone(), self.level(), Location::caller()),
        };
        report.set_location(self.location_frame(app_crates));

        let context = self.report_context();
        if !context.is_empty() {
            report.set_context("log", Value::Object(context.into_iter().collect()));
        }
        report.entry_point = Some(resolve_entry_point(|| self.entry_point.clone()));

        report
    }

    /// Returns the place that wrote the line, as the frame of a report. Flare
    /// needs at least one frame, also when the source file is unknown.
    fn location_frame(&self, app_crates: &[String]) -> Frame {
        Frame {
            file: self.file.clone().unwrap_or_else(|| "<unknown>".to_owned()),
            line_number: self.line.unwrap_or(0),
            column_number: None,
            method: None,
            class: None,
            is_application_frame: self
                .file
                .as_deref()
                .is_some_and(|file| is_application_file(Path::new(file), app_crates)),
            instruction_addr: None,
        }
    }

    /// Returns the `log` context of a report: the fields of the line. When the
    /// report shows the error of the line, the context also gets the message of
    /// the line, unless it is empty or the same as the message of the error.
    fn report_context(&self) -> BTreeMap<String, Value> {
        let mut context = fields_to_json(&self.fields);
        if let Some(error) = &self.error
            && !self.message.is_empty()
            && self.message != error.message
        {
            context.insert("message".to_owned(), Value::from(self.message.clone()));
        }

        context
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use tracing_subscriber::Registry;
    use tracing_subscriber::registry::LookupSpan;

    use flareapp_otlp::{AnyValue, Resource};

    use super::*;
    use crate::entry_point::SpanEntryPoint;
    use crate::scope::with_scope;
    use crate::test_support::{attribute, serial};

    fn line() -> LogLine {
        let mut line = LogLine::new("shop::checkout", "payment declined", Severity::Warn);
        line.fields = vec![KeyValue::new("order_id", 7_i64)];
        line.file = Some("src/checkout.rs".to_owned());
        line.line = Some(42);

        line
    }

    /// Turns the line into an error report, and returns the JSON that Flare gets.
    fn report_json(line: &LogLine) -> Value {
        let mut report = line.to_report(&[]);
        report.resolve_entry_point();
        let resource = Resource::new(Vec::new());

        let body = report.resolve_frames(false).encode(&resource).unwrap();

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

    #[derive(Debug)]
    struct ForeignKeyViolation;

    impl fmt::Display for ForeignKeyViolation {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("insert violates foreign key constraint")
        }
    }

    impl Error for ForeignKeyViolation {}

    #[derive(Debug)]
    enum QueryFailed {
        Database(ForeignKeyViolation),
    }

    impl fmt::Display for QueryFailed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("error returned from database")
        }
    }

    impl Error for QueryFailed {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            let Self::Database(violation) = self;

            Some(violation)
        }
    }

    fn line_with_error() -> LogLine {
        let mut line = line();
        line.error = Some(LoggedError::new(&QueryFailed::Database(
            ForeignKeyViolation,
        )));

        line
    }

    #[test]
    fn reports_of_lines_with_an_error_report_the_error() {
        let json = report_json(&line_with_error());

        assert_eq!(
            (&json["exceptionClass"], &json["message"], &json["level"]),
            (
                &json!("Database"),
                &json!("error returned from database"),
                &Value::Null
            )
        );
    }

    #[test]
    fn reports_of_lines_with_an_error_keep_the_message_as_context() {
        let json = report_json(&line_with_error());

        assert_eq!(
            json["attributes"]["context.custom"]["log"],
            json!({ "message": "payment declined", "order_id": 7 })
        );
    }

    #[test]
    fn reports_of_lines_with_an_error_list_its_causes_as_context() {
        let json = report_json(&line_with_error());

        assert_eq!(
            json["attributes"]["context.custom"]["error"],
            json!({ "sources": [{
                "class": "ForeignKeyViolation",
                "message": "insert violates foreign key constraint",
            }] })
        );
    }

    #[test]
    fn reports_of_lines_with_an_error_without_causes_have_no_error_context() {
        let mut line = line();
        line.error = Some(LoggedError::new(&ForeignKeyViolation));

        let json = report_json(&line);

        assert_eq!(json["attributes"]["context.custom"]["error"], Value::Null);
    }

    /// Like the panic message that `tracing-panic` logs from its own file.
    #[test]
    fn reports_of_lines_from_a_dependency_have_no_application_frame() {
        let mut line = line();
        line.file = Some(
            "/home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tracing-panic-0.1.2/src/lib.rs"
                .to_owned(),
        );

        let json = report_json(&line);

        assert_eq!(json["stacktrace"][0]["isApplicationFrame"], false);
    }

    #[test]
    fn reports_of_lines_from_the_app_have_an_application_frame() {
        let json = report_json(&line());

        assert_eq!(json["stacktrace"][0]["isApplicationFrame"], true);
    }

    #[test]
    fn reports_without_a_file_have_no_application_frame() {
        let mut line = line();
        line.file = None;

        let json = report_json(&line);

        assert_eq!(json["stacktrace"][0]["isApplicationFrame"], false);
    }
}

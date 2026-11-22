use std::borrow::Cow;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use crate::{InstrumentationScope, KeyValue, Resource, SpanId, TraceId, now_unix_nanos};

/// How serious a log record is.
///
/// OTLP has 24 severity numbers in 6 groups. The Flare client uses the lowest
/// number of each group, as OTLP advises for sources with one level for each
/// group. Flare rejects `0` ("not specified"), so there is no variant for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Severity {
    /// Very detailed information, usually only useful while debugging.
    Trace = 1,
    /// Information for debugging.
    Debug = 5,
    /// Normal events, like a user logging in.
    Info = 9,
    /// Something unexpected that the application can handle.
    Warn = 13,
    /// An error that made an operation fail.
    Error = 17,
    /// An error that stops the application.
    Fatal = 21,
}

impl Severity {
    /// Returns the name of the level, like `INFO`. It is sent as `severityText`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        }
    }
}

impl Serialize for Severity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

/// One log line, or an event like an exception.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    /// When the log happened, in nanoseconds since the Unix epoch.
    pub time_unix_nano: u64,
    /// When this library recorded the log, in nanoseconds since the Unix epoch.
    pub observed_time_unix_nano: u64,
    /// How serious the log is.
    pub severity_number: Severity,
    /// The name of the severity, like `INFO`.
    pub severity_text: Cow<'static, str>,
    /// The log message. Always a `stringValue`, because Flare's ingress fails on
    /// structured messages.
    #[serde(serialize_with = "serialize_string_value")]
    pub body: String,
    /// Extra details about the log, like `user.id`.
    pub attributes: Vec<KeyValue>,
    /// How many attributes were left out because of limits.
    pub dropped_attributes_count: u32,
    /// W3C trace flags. `1` means the trace is sampled.
    pub flags: u32,
    /// The trace this log belongs to, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<TraceId>,
    /// The span this log was written in, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_id: Option<SpanId>,
    /// Set when the record describes an event, like `exception`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_name: Option<Cow<'static, str>>,
}

/// Writes a string as an OTLP `AnyValue`: `{"stringValue": "..."}`.
fn serialize_string_value<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(1))?;
    map.serialize_entry("stringValue", value)?;

    map.end()
}

impl LogRecord {
    /// Creates a log record with the current time and no attributes.
    pub fn new(severity: Severity, body: String) -> Self {
        let now = now_unix_nanos();

        Self {
            time_unix_nano: now,
            observed_time_unix_nano: now,
            severity_number: severity,
            severity_text: Cow::Borrowed(severity.as_str()),
            body,
            attributes: Vec::new(),
            dropped_attributes_count: 0,
            flags: 0,
            trace_id: None,
            span_id: None,
            event_name: None,
        }
    }
}

/// The log records of one instrumentation scope. Each `ScopeLogs` becomes one
/// `scopeLogs` entry of a `/v1/logs` request.
///
/// Flare shows the scope name as the target of each log in Rust projects, so the
/// Flare client uses one scope for each `tracing` or `log` target.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ScopeLogs<'a> {
    /// What recorded the log records, like the target `my_app::billing`.
    pub scope: InstrumentationScope,
    /// The log records of this scope.
    pub log_records: Vec<&'a LogRecord>,
}

impl<'a> ScopeLogs<'a> {
    /// Creates the logs of one scope, from the scope and the records it recorded.
    pub fn new(scope: InstrumentationScope, log_records: Vec<&'a LogRecord>) -> Self {
        Self { scope, log_records }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportLogsServiceRequest<'a> {
    resource_logs: [ResourceLogs<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResourceLogs<'a> {
    resource: &'a Resource,
    scope_logs: &'a [ScopeLogs<'a>],
}

/// Encodes log records as the JSON body for `/v1/logs`. All records share one
/// resource, and each [`ScopeLogs`] becomes one `scopeLogs` entry.
///
/// # Errors
///
/// Returns an error when the records cannot be turned into JSON. With these types,
/// this does not happen in practice.
pub fn encode_logs_json(
    resource: &Resource,
    scope_logs: &[ScopeLogs<'_>],
) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&ExportLogsServiceRequest {
        resource_logs: [ResourceLogs {
            resource,
            scope_logs,
        }],
    })
}

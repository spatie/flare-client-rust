//! The OTLP data model for the Flare client: the types that describe log records and
//! spans, and their protobuf and JSON encoding.
//!
//! OTLP is the OpenTelemetry protocol, the standard format for logs and traces. The
//! types follow version 1.11 of the OTLP proto definitions.
//!
//! Protobuf is the default encoding, as in the OpenTelemetry SDKs.
//! [`encode_traces_protobuf`] and [`encode_logs_protobuf`] copy the types of this
//! crate into the generated types of `opentelemetry-proto` and write the bytes.
//!
//! The JSON follows the OTLP/JSON rules, with two choices that Flare's ingress
//! required before it accepted all of OTLP/JSON. Receivers that follow the
//! protobuf JSON rules accept them too.
//!
//! - 64-bit integers, like timestamps, are written as JSON numbers, not as strings.
//! - Fields with default values are written too: empty lists, zero counts, and
//!   `parentSpanId: null` for a span without a parent. Only the `traceId`,
//!   `spanId` and `eventName` of a log record and the status `message` are left
//!   out when they have no value.
//!
//! Applications do not use this crate directly. `flareapp-core` and the Flare
//! integrations use it.

mod common;
mod ids;
mod logs;
mod protobuf;
mod response;
mod trace;

use std::time::{SystemTime, UNIX_EPOCH};

pub use common::{
    AnyValue, ArrayValue, InstrumentationScope, KeyValue, KeyValueList, Resource, find_attribute,
};
pub use ids::{SpanId, TraceId, parse_hex};
pub use logs::{LogRecord, ScopeLogs, Severity, encode_logs_json};
pub use protobuf::{encode_logs_protobuf, encode_traces_protobuf};
pub use response::{ExportKind, PartialSuccess, partial_success_json, partial_success_protobuf};
pub use trace::{Event, Link, Span, SpanKind, Status, StatusCode, encode_traces_json};

/// Returns the current time in nanoseconds since 1 January 1970, the Unix epoch.
/// Returns `0` when the system clock is set to a date before 1970.
pub fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests;

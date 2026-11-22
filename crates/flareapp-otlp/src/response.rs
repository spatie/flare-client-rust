//! Reads the partial success of an OTLP export response. With a partial success,
//! the server accepted the request, but it rejected some log records or spans, or
//! it sent a warning.

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceResponse;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse;
use prost::Message;
use serde_json::Value;

/// The kind of records that an export request sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    /// Log records, sent to `/v1/logs`.
    Logs,
    /// Spans, sent to `/v1/traces`.
    Traces,
}

/// What an OTLP server reports about the records that it did not accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialSuccess {
    /// How many log records or spans the server rejected.
    pub rejected: i64,
    /// Why the server rejected them, or a warning. It can be empty.
    pub message: String,
}

impl PartialSuccess {
    /// Returns `None` when the server rejected nothing and sent no message. That
    /// means that the request fully succeeded.
    fn new(rejected: i64, message: String) -> Option<Self> {
        (rejected != 0 || !message.is_empty()).then_some(Self { rejected, message })
    }
}

/// Reads the partial success from the protobuf body of an export response.
///
/// Returns `None` when the body is not a valid response, or when the server
/// accepted every record without a warning.
pub fn partial_success_protobuf(kind: ExportKind, body: &[u8]) -> Option<PartialSuccess> {
    match kind {
        ExportKind::Logs => {
            let partial = ExportLogsServiceResponse::decode(body)
                .ok()?
                .partial_success?;

            PartialSuccess::new(partial.rejected_log_records, partial.error_message)
        }
        ExportKind::Traces => {
            let partial = ExportTraceServiceResponse::decode(body)
                .ok()?
                .partial_success?;

            PartialSuccess::new(partial.rejected_spans, partial.error_message)
        }
    }
}

/// Reads the partial success from the OTLP/JSON body of an export response.
///
/// The count of rejected records can be a JSON number or a string, because
/// OTLP/JSON writes 64-bit integers as strings. Returns `None` when the body is not
/// a valid response, or when the server accepted every record without a warning.
pub fn partial_success_json(kind: ExportKind, body: &[u8]) -> Option<PartialSuccess> {
    let rejected_key = match kind {
        ExportKind::Logs => "rejectedLogRecords",
        ExportKind::Traces => "rejectedSpans",
    };
    let response: Value = serde_json::from_slice(body).ok()?;
    let partial = response.get("partialSuccess")?;
    let rejected = match partial.get(rejected_key) {
        None => 0,
        Some(Value::String(count)) => count.parse().ok()?,
        Some(count) => count.as_i64()?,
    };
    let message = partial
        .get("errorMessage")
        .and_then(Value::as_str)
        .unwrap_or_default();

    PartialSuccess::new(rejected, message.to_owned())
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsPartialSuccess;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTracePartialSuccess;

    use super::*;

    #[test]
    fn reads_rejected_log_records_from_protobuf() {
        let body = ExportLogsServiceResponse {
            partial_success: Some(ExportLogsPartialSuccess {
                rejected_log_records: 2,
                error_message: "body too long".to_owned(),
            }),
        }
        .encode_to_vec();

        assert_eq!(
            partial_success_protobuf(ExportKind::Logs, &body),
            Some(PartialSuccess {
                rejected: 2,
                message: "body too long".to_owned()
            })
        );
    }

    #[test]
    fn reads_rejected_spans_from_protobuf() {
        let body = ExportTraceServiceResponse {
            partial_success: Some(ExportTracePartialSuccess {
                rejected_spans: 3,
                error_message: String::new(),
            }),
        }
        .encode_to_vec();

        assert_eq!(
            partial_success_protobuf(ExportKind::Traces, &body).map(|partial| partial.rejected),
            Some(3)
        );
    }

    #[test]
    fn an_empty_protobuf_body_is_a_full_success() {
        assert_eq!(partial_success_protobuf(ExportKind::Logs, &[]), None);
    }

    #[test]
    fn reads_a_rejected_count_written_as_a_json_string() {
        let body = br#"{"partialSuccess":{"rejectedLogRecords":"5","errorMessage":"too old"}}"#;

        assert_eq!(
            partial_success_json(ExportKind::Logs, body),
            Some(PartialSuccess {
                rejected: 5,
                message: "too old".to_owned()
            })
        );
    }

    #[test]
    fn reads_a_rejected_count_written_as_a_json_number() {
        let body = br#"{"partialSuccess":{"rejectedSpans":4}}"#;

        assert_eq!(
            partial_success_json(ExportKind::Traces, body).map(|partial| partial.rejected),
            Some(4)
        );
    }

    #[test]
    fn an_empty_json_partial_success_is_a_full_success() {
        let body = br#"{"partialSuccess":{}}"#;

        assert_eq!(partial_success_json(ExportKind::Logs, body), None);
    }
}

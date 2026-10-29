use std::borrow::Cow;

use super::*;

const TRACE_ID_BYTES: [u8; 16] = [
    0x5b, 0x8e, 0xfa, 0xf6, 0x9a, 0x4d, 0x3c, 0x2b, 0x1e, 0x0f, 0x6a, 0x7b, 0x8c, 0x9d, 0xae, 0xbf,
];
const TRACE_ID: TraceId = TraceId::from_bytes(TRACE_ID_BYTES);
const ROOT_SPAN_ID: SpanId = SpanId::from_bytes([0x05, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f, 0x70]);
const CHILD_SPAN_ID: SpanId = SpanId::from_bytes([0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0x07, 0x18]);
const START: u64 = 1_761_645_600_000_000_000;

fn resource() -> Resource {
    Resource {
        attributes: vec![
            KeyValue::new("service.name", "shop"),
            KeyValue::new("telemetry.sdk.language", "rust"),
        ],
        dropped_attributes_count: 0,
    }
}

fn scope() -> InstrumentationScope {
    InstrumentationScope::new("flareapp", "0.1.0")
}

/// Returns a span without a parent, with fixed ids and times, so test output stays the same.
fn span() -> Span {
    Span {
        trace_id: TRACE_ID,
        span_id: ROOT_SPAN_ID,
        trace_state: String::new(),
        parent_span_id: None,
        flags: 1,
        name: Cow::Borrowed("GET /users/{id}"),
        kind: SpanKind::Server,
        start_time_unix_nano: START,
        end_time_unix_nano: START + 25_000_000,
        attributes: vec![
            KeyValue::new("flare.span_type", "rust_request"),
            KeyValue::new("http.request.method", "GET"),
            KeyValue::new("http.response.status_code", 200_i64),
        ],
        dropped_attributes_count: 0,
        events: vec![Event {
            time_unix_nano: START + 1_000_000,
            name: Cow::Borrowed("Cache hit - user:42"),
            attributes: vec![KeyValue::new("cache.result", "hit")],
            dropped_attributes_count: 0,
        }],
        dropped_events_count: 0,
        links: Vec::new(),
        dropped_links_count: 0,
        status: Status {
            message: None,
            code: StatusCode::Unset,
        },
    }
}

fn child_span() -> Span {
    Span {
        span_id: CHILD_SPAN_ID,
        parent_span_id: Some(ROOT_SPAN_ID),
        name: Cow::Borrowed("Query - select * from users where id = ?"),
        kind: SpanKind::Client,
        start_time_unix_nano: START + 2_000_000,
        end_time_unix_nano: START + 4_000_000,
        attributes: vec![
            KeyValue::new("flare.span_type", "rust_query"),
            KeyValue::new("db.statement", "select * from users where id = ?"),
            KeyValue::new("db.sql.bindings", vec![42_i64]),
            KeyValue::new("db.duration_ms", 2.5),
            KeyValue::new("db.cached", false),
        ],
        events: Vec::new(),
        links: vec![Link {
            trace_id: TRACE_ID,
            span_id: ROOT_SPAN_ID,
            trace_state: String::new(),
            attributes: Vec::new(),
            dropped_attributes_count: 0,
            flags: 1,
        }],
        status: Status {
            message: Some("deadlock".to_owned()),
            code: StatusCode::Error,
        },
        ..span()
    }
}

fn log_records() -> Vec<LogRecord> {
    let mut correlated = LogRecord::new(Severity::Info, "User logged in".to_owned());
    correlated.time_unix_nano = START;
    correlated.observed_time_unix_nano = START;
    correlated.attributes = vec![KeyValue::new("user.id", "42")];
    correlated.flags = 1;
    correlated.trace_id = Some(TRACE_ID);
    correlated.span_id = Some(ROOT_SPAN_ID);

    let mut plain = LogRecord::new(Severity::Error, "Payment failed".to_owned());
    plain.time_unix_nano = START + 1;
    plain.observed_time_unix_nano = START + 1;
    plain.event_name = Some(Cow::Borrowed("payment.failed"));

    vec![correlated, plain]
}

fn encoded_traces() -> Vec<u8> {
    encode_traces(&resource(), &scope(), &[span(), child_span()]).unwrap()
}

fn encoded_logs() -> Vec<u8> {
    encode_logs(&resource(), &scope(), &log_records()).unwrap()
}

#[test]
fn ids_are_lowercase_hex() {
    assert_eq!(TRACE_ID.to_string(), "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
    assert_eq!(ROOT_SPAN_ID.to_string(), "051a2b3c4d5e6f70");
}

#[test]
fn reads_ids_from_lowercase_hex() {
    assert_eq!(
        TraceId::from_hex("5b8efaf69a4d3c2b1e0f6a7b8c9daebf"),
        Some(TRACE_ID)
    );
    assert_eq!(SpanId::from_hex("051a2b3c4d5e6f70"), Some(ROOT_SPAN_ID));
}

#[test]
fn rejects_uppercase_hex_ids() {
    assert_eq!(SpanId::from_hex("051A2B3C4D5E6F70"), None);
}

#[test]
fn rejects_ids_of_the_wrong_length() {
    assert_eq!(SpanId::from_hex("051a2b3c4d5e6f7"), None);
}

#[test]
fn rejects_all_zero_ids() {
    assert_eq!(SpanId::from_hex("0000000000000000"), None);
}

#[test]
fn rejects_ids_that_are_not_hex() {
    assert_eq!(TraceId::from_hex("5b8efaf69a4d3c2b1e0f6a7b8c9daebg"), None);
}

#[test]
fn random_ids_are_never_zero() {
    for _ in 0..1000 {
        assert_ne!(TraceId::random().to_string(), "0".repeat(32));
        assert_ne!(SpanId::random().to_string(), "0".repeat(16));
    }
}

#[test]
fn values_use_otlp_typed_fields() {
    let json = |value: AnyValue| serde_json::to_string(&value).unwrap();

    assert_eq!(json("hi".into()), r#"{"stringValue":"hi"}"#);
    assert_eq!(json(true.into()), r#"{"boolValue":true}"#);
    assert_eq!(json(42_i64.into()), r#"{"intValue":42}"#);
    assert_eq!(json(1.5.into()), r#"{"doubleValue":1.5}"#);
    assert_eq!(json(f64::NAN.into()), r#"{"stringValue":"NaN"}"#);
    assert_eq!(
        json(vec!["a", "b"].into()),
        r#"{"arrayValue":{"values":[{"stringValue":"a"},{"stringValue":"b"}]}}"#
    );
}

#[test]
fn small_unsigned_numbers_are_integers() {
    assert_eq!(AnyValue::from(7_u64), AnyValue::Int(7));
}

#[test]
fn huge_unsigned_numbers_become_text() {
    assert_eq!(
        AnyValue::from(u64::MAX),
        AnyValue::String(u64::MAX.to_string())
    );
}

#[test]
fn traces_match_the_snapshot() {
    let value: serde_json::Value = serde_json::from_slice(&encoded_traces()).unwrap();

    insta::assert_json_snapshot!(value);
}

#[test]
fn logs_match_the_snapshot() {
    let value: serde_json::Value = serde_json::from_slice(&encoded_logs()).unwrap();

    insta::assert_json_snapshot!(value);
}

#[test]
fn root_spans_have_a_null_parent() {
    let value: serde_json::Value = serde_json::from_slice(&encoded_traces()).unwrap();
    let root = &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0];

    assert!(root.as_object().unwrap().contains_key("parentSpanId"));
    assert!(root["parentSpanId"].is_null());
}

/// Checks that the official OTLP types for Rust can read the JSON we send.
mod spec {
    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value;

    use super::*;

    /// Removes `"parentSpanId": null` from the JSON.
    ///
    /// Protobuf's JSON rules say "null is valid for any field and leaves the field
    /// unset", but `opentelemetry-proto` rejects it. So we remove those nulls before
    /// parsing.
    fn without_null_parents(json: &[u8]) -> serde_json::Value {
        let mut value: serde_json::Value = serde_json::from_slice(json).unwrap();

        for resource_spans in value["resourceSpans"].as_array_mut().unwrap() {
            for scope_spans in resource_spans["scopeSpans"].as_array_mut().unwrap() {
                for span in scope_spans["spans"].as_array_mut().unwrap() {
                    let span = span.as_object_mut().unwrap();
                    if span
                        .get("parentSpanId")
                        .is_some_and(serde_json::Value::is_null)
                    {
                        span.remove("parentSpanId");
                    }
                }
            }
        }

        value
    }

    #[test]
    fn traces_are_valid_otlp() {
        let request: ExportTraceServiceRequest =
            serde_json::from_value(without_null_parents(&encoded_traces())).unwrap();

        let spans = &request.resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].trace_id, TRACE_ID_BYTES);
        assert_eq!(spans[0].parent_span_id, Vec::<u8>::new());
        assert_eq!(spans[1].parent_span_id, spans[0].span_id);
        assert_eq!(spans[0].start_time_unix_nano, START);
        assert_eq!(spans[0].kind, 2);
        assert_eq!(spans[1].status.as_ref().unwrap().code, 2);
    }

    #[test]
    fn logs_are_valid_otlp() {
        let request: ExportLogsServiceRequest = serde_json::from_slice(&encoded_logs()).unwrap();

        let records = &request.resource_logs[0].scope_logs[0].log_records;
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].severity_number, 9);
        assert_eq!(records[0].time_unix_nano, START);
        assert_eq!(records[0].trace_id.len(), 16);
        assert_eq!(records[1].event_name, "payment.failed");
        assert_eq!(
            records[0].body.as_ref().and_then(|body| body.value.clone()),
            Some(Value::StringValue("User logged in".to_owned()))
        );
    }
}

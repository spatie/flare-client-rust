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
    Resource::new(vec![
        KeyValue::new("service.name", "shop"),
        KeyValue::new("telemetry.sdk.language", "rust"),
    ])
}

fn scope() -> InstrumentationScope {
    InstrumentationScope::new("flareapp", "0.1.0")
}

/// Returns a span without a parent, with fixed ids and times, so test output stays the same.
fn span() -> Span {
    Span {
        flags: 0x101,
        start_time_unix_nano: START,
        end_time_unix_nano: START + 25_000_000,
        attributes: vec![
            KeyValue::new("flare.span_type", "request"),
            KeyValue::new("http.request.method", "GET"),
            KeyValue::new("http.response.status_code", 200_i64),
        ],
        events: vec![Event::new(
            START + 1_000_000,
            "Cache hit - user:42",
            vec![KeyValue::new("cache.result", "hit")],
        )],
        ..Span::new(TRACE_ID, ROOT_SPAN_ID, "GET /users/{id}", SpanKind::Server)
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
            KeyValue::new("flare.span_type", "query"),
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
    encode_traces_json(&resource(), &scope(), &[span(), child_span()]).unwrap()
}

/// Puts the first log record in the scope `shop::auth` and the second in
/// `shop::checkout`, so the request has two `scopeLogs` entries.
fn scope_logs(records: &[LogRecord]) -> Vec<ScopeLogs<'_>> {
    records
        .iter()
        .zip(["shop::auth", "shop::checkout"])
        .map(|(record, target)| {
            ScopeLogs::new(InstrumentationScope::new(target, "0.1.0"), vec![record])
        })
        .collect()
}

fn encoded_logs() -> Vec<u8> {
    encode_logs_json(&resource(), &scope_logs(&log_records())).unwrap()
}

fn encoded_traces_protobuf() -> Vec<u8> {
    encode_traces_protobuf(&resource(), &scope(), &[span(), child_span()])
}

/// Returns `span()` with a new span id, recorded by the library `scope`.
fn span_of(scope: InstrumentationScope, span_id: u8) -> Span {
    Span {
        span_id: SpanId::from_bytes([span_id; 8]),
        scope: Some(scope),
        ..span()
    }
}

/// Returns a span of the Flare client, a span of `laravel` without a version, a
/// second span of the Flare client, and a span of `sqlx` with a version.
fn spans_of_three_scopes() -> [Span; 4] {
    let mut sqlx = InstrumentationScope::new("sqlx", "0.9.0");
    sqlx.attributes = vec![KeyValue::new("driver", "sqlite")];

    [
        span(),
        span_of(InstrumentationScope::new("laravel", ""), 1),
        child_span(),
        span_of(sqlx, 2),
    ]
}

fn encoded_logs_protobuf() -> Vec<u8> {
    encode_logs_protobuf(&resource(), &scope_logs(&log_records()))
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
fn string_values_have_their_text() {
    assert_eq!(AnyValue::from("GET").as_str(), Some("GET"));
}

#[test]
fn other_values_have_no_text() {
    assert_eq!(AnyValue::Int(7).as_str(), None);
}

#[test]
fn find_attribute_returns_the_first_attribute_with_the_key() {
    let attributes = [
        KeyValue::new("order_id", 7_i64),
        KeyValue::new("order_id", 8_i64),
    ];

    assert_eq!(
        find_attribute(&attributes, "order_id"),
        Some(&AnyValue::Int(7))
    );
}

#[test]
fn find_attribute_returns_none_without_the_key() {
    let attributes = [KeyValue::new("order_id", 7_i64)];

    assert_eq!(find_attribute(&attributes, "user_id"), None);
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

/// Returns `value` as pretty JSON with sorted keys, for a snapshot.
///
/// `snapshot_json` in the test support of `flareapp-core` does the same, but this
/// crate cannot use `flareapp-core`. The comment there explains why.
fn snapshot_json(mut value: serde_json::Value) -> String {
    value.sort_all_objects();

    serde_json::to_string_pretty(&value).unwrap()
}

#[test]
fn traces_match_the_snapshot() {
    let value: serde_json::Value = serde_json::from_slice(&encoded_traces()).unwrap();

    insta::assert_snapshot!(snapshot_json(value));
}

#[test]
fn logs_match_the_snapshot() {
    let value: serde_json::Value = serde_json::from_slice(&encoded_logs()).unwrap();

    insta::assert_snapshot!(snapshot_json(value));
}

#[test]
fn root_spans_have_a_null_parent() {
    let value: serde_json::Value = serde_json::from_slice(&encoded_traces()).unwrap();
    let root = &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0];

    assert_eq!(root.get("parentSpanId"), Some(&serde_json::Value::Null));
}

/// Returns the `scopeSpans` entries of `spans_of_three_scopes()` in JSON.
fn scope_spans_json() -> Vec<serde_json::Value> {
    let body = encode_traces_json(&resource(), &scope(), &spans_of_three_scopes()).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();

    value["resourceSpans"][0]["scopeSpans"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn spans_get_one_scope_spans_entry_for_each_scope() {
    let entries = scope_spans_json();

    let names: Vec<_> = entries
        .iter()
        .map(|entry| entry["scope"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["flareapp", "laravel", "sqlx"]);
}

#[test]
fn spans_of_one_scope_share_an_entry_in_order() {
    let entries = scope_spans_json();

    let span_ids: Vec<_> = entries[0]["spans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|span| span["spanId"].as_str().unwrap())
        .collect();
    assert_eq!(span_ids, ["051a2b3c4d5e6f70", "a1b2c3d4e5f60718"]);
    assert_eq!(entries[1]["spans"][0]["spanId"], "0101010101010101");
}

#[test]
fn a_scope_keeps_its_version_and_attributes() {
    let entries = scope_spans_json();

    assert_eq!(
        entries[2]["scope"],
        serde_json::json!({
            "name": "sqlx",
            "version": "0.9.0",
            "attributes": [{ "key": "driver", "value": { "stringValue": "sqlite" } }],
            "droppedAttributesCount": 0,
        })
    );
}

#[test]
fn a_scope_without_a_version_gets_the_version_of_the_flare_client() {
    let entries = scope_spans_json();

    assert_eq!(entries[1]["scope"]["version"], "0.1.0");
}

#[test]
fn the_scope_is_not_a_field_of_the_span() {
    let entries = scope_spans_json();

    assert_eq!(entries[1]["spans"][0].get("scope"), None);
}

/// Checks that the official OTLP types for Rust can read the JSON and the protobuf
/// we send, and that both hold the same data.
mod spec {
    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use prost::Message;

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

    /// Parses traces in OTLP/JSON with the official OTLP types.
    fn json_traces(json: &[u8]) -> ExportTraceServiceRequest {
        serde_json::from_value(without_null_parents(json)).unwrap()
    }

    #[test]
    fn traces_are_valid_otlp() {
        let request = json_traces(&encoded_traces());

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

        let scope_logs = &request.resource_logs[0].scope_logs;
        let scopes: Vec<_> = scope_logs
            .iter()
            .filter_map(|entry| entry.scope.as_ref())
            .map(|scope| scope.name.as_str())
            .collect();
        assert_eq!(scopes, ["shop::auth", "shop::checkout"]);

        let records: Vec<_> = scope_logs
            .iter()
            .flat_map(|entry| &entry.log_records)
            .collect();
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

    #[test]
    fn protobuf_traces_hold_the_same_data_as_the_json() {
        let protobuf = ExportTraceServiceRequest::decode(encoded_traces_protobuf().as_slice());

        assert_eq!(protobuf.unwrap(), json_traces(&encoded_traces()));
    }

    #[test]
    fn protobuf_logs_hold_the_same_data_as_the_json() {
        let protobuf = ExportLogsServiceRequest::decode(encoded_logs_protobuf().as_slice());
        let json: ExportLogsServiceRequest = serde_json::from_slice(&encoded_logs()).unwrap();

        assert_eq!(protobuf.unwrap(), json);
    }

    #[test]
    fn protobuf_root_spans_have_an_empty_parent() {
        let request =
            ExportTraceServiceRequest::decode(encoded_traces_protobuf().as_slice()).unwrap();

        let spans = &request.resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans[0].parent_span_id, Vec::<u8>::new());
        assert_eq!(spans[0].trace_id, TRACE_ID_BYTES);
        assert_eq!(spans[0].flags, 0x101);
    }

    #[test]
    fn protobuf_groups_the_spans_by_scope_like_the_json() {
        let spans = spans_of_three_scopes();

        let protobuf = encode_traces_protobuf(&resource(), &scope(), &spans);
        let json = encode_traces_json(&resource(), &scope(), &spans).unwrap();

        let request = ExportTraceServiceRequest::decode(protobuf.as_slice()).unwrap();
        let scopes: Vec<_> = request.resource_spans[0]
            .scope_spans
            .iter()
            .map(|entry| {
                let scope = entry.scope.as_ref().unwrap();

                (
                    scope.name.as_str(),
                    scope.version.as_str(),
                    entry.spans.len(),
                )
            })
            .collect();
        assert_eq!(
            scopes,
            [
                ("flareapp", "0.1.0", 2),
                ("laravel", "0.1.0", 1),
                ("sqlx", "0.9.0", 1)
            ]
        );
        assert_eq!(request, json_traces(&json));
    }

    #[test]
    fn protobuf_keeps_nested_values() {
        let order = KeyValueList {
            values: vec![
                KeyValue::new("id", 7_i64),
                KeyValue::new("items", vec!["book", "pen"]),
            ],
        };
        let nested = Span {
            attributes: vec![KeyValue::new("order", AnyValue::Kvlist(order))],
            ..span()
        };

        let protobuf = encode_traces_protobuf(&resource(), &scope(), [&nested]);
        let json = encode_traces_json(&resource(), &scope(), [&nested]).unwrap();

        assert_eq!(
            ExportTraceServiceRequest::decode(protobuf.as_slice()).unwrap(),
            json_traces(&json)
        );
    }
}

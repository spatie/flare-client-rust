use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

use flareapp_core::{Config, Request, Response, Transport, TransportError};

use super::*;

/// The tests share the global Flare client, so they run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default)]
struct Recorder {
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Transport for Recorder {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        Ok(Response::new(201))
    }
}

impl Recorder {
    fn bodies(&self, path: &str) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.url.ends_with(path))
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect()
    }
}

/// Starts Flare with a recording transport and runs `work` with `layer`.
fn run<W: FnOnce()>(layer: FlareLayer, work: W) -> Recorder {
    run_traced(0.0, layer, work)
}

/// Like [`run`], with tracing turned on at `sample_rate`.
fn run_traced<W: FnOnce()>(sample_rate: f64, layer: FlareLayer, work: W) -> Recorder {
    let _serial: MutexGuard<'_, ()> = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let recorder = Recorder::default();
    let flare = flareapp_core::init(
        Config::new()
            .api_key("secret")
            .traces_sample_rate(sample_rate)
            .transport(recorder.clone()),
    );

    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || {
        flareapp_core::with_scope(|_| {}, work);
    });

    flareapp_core::flush(Duration::from_secs(2));
    drop(flare);
    recorder
}

fn log_records(recorder: &Recorder) -> Vec<Value> {
    recorder
        .bodies("/v1/logs")
        .iter()
        .flat_map(|body| {
            body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

fn attribute<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    record["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

#[test]
fn sends_no_logs_by_default() {
    let recorder = run(layer(), || tracing::info!("order placed"));

    assert_eq!(log_records(&recorder), Vec::<Value>::new());
}

#[test]
fn sends_logs_from_the_chosen_level() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::debug!("too detailed");
        tracing::warn!("slow checkout");
    });

    let bodies: Vec<Value> = log_records(&recorder)
        .iter()
        .map(|record| record["body"].clone())
        .collect();
    assert_eq!(bodies, [json!({ "stringValue": "slow checkout" })]);
}

#[test]
fn logs_get_the_otlp_severity() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("order placed");
    });

    let records = log_records(&recorder);
    assert_eq!(
        (&records[0]["severityNumber"], &records[0]["severityText"]),
        (&json!(9), &json!("INFO"))
    );
}

#[test]
fn log_fields_keep_their_types() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!(order_id = 7, paid = true, total = 9.5, "order placed");
    });

    let records = log_records(&recorder);
    let fields: Vec<Option<&Value>> = ["order_id", "paid", "total"]
        .iter()
        .map(|key| attribute(&records[0], key))
        .collect();
    assert_eq!(
        fields,
        [
            Some(&json!({ "intValue": 7 })),
            Some(&json!({ "boolValue": true })),
            Some(&json!({ "doubleValue": 9.5 })),
        ]
    );
}

#[test]
fn debug_fields_are_sent_as_text() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!(user = ?Some("ada"), "slow checkout");
    });

    let records = log_records(&recorder);
    assert_eq!(
        attribute(&records[0], "user"),
        Some(&json!({ "stringValue": "Some(\"ada\")" }))
    );
}

#[test]
fn logs_have_the_target_and_code_location() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("order placed");
    });

    let records = log_records(&recorder);
    assert_eq!(
        attribute(&records[0], "tracing.target"),
        Some(&json!({ "stringValue": "flareapp_tracing::tests" }))
    );
    assert!(attribute(&records[0], "code.file.path").is_some());
    assert!(attribute(&records[0], "code.line.number").is_some());
}

#[test]
fn error_reports_show_recent_events_as_breadcrumbs() {
    let recorder = run(layer(), || {
        tracing::debug!("not a breadcrumb");
        tracing::info!(order_id = 7, "checkout started");
        tracing::warn!("payment slow");
        let client = flareapp_core::current().unwrap();
        client.send_report(flareapp_core::Report::new(
            "my_app::Failed",
            "failed",
            std::panic::Location::caller(),
        ));
    });

    let reports = recorder.bodies("/v1/errors");
    let events = reports[0]["events"].as_array().unwrap();
    let messages: Vec<&Value> = events
        .iter()
        .map(|event| &event["attributes"]["log.message"])
        .collect();

    assert_eq!(
        messages,
        [&json!("checkout started"), &json!("payment slow")]
    );
    assert_eq!(events[0]["type"], "rust_log");
    assert_eq!(events[0]["attributes"]["log.level"], "info");
    assert_eq!(events[0]["attributes"]["log.context"]["order_id"], 7);
    assert_eq!(events[1]["attributes"]["log.level"], "warning");
}

#[test]
fn reports_error_events_when_asked() {
    let recorder = run(layer().report_errors(true), || {
        tracing::error!(order_id = 7, "payment failed");
    });

    let reports = recorder.bodies("/v1/errors");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["exceptionClass"], "Log");
    assert_eq!(reports[0]["message"], "payment failed");
    assert_eq!(reports[0]["level"], "error");
    assert!(
        reports[0]["stacktrace"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("tests.rs")
    );
    assert_eq!(
        reports[0]["attributes"]["context.custom"]["log"]["order_id"],
        7
    );
}

fn spans(recorder: &Recorder) -> Vec<Value> {
    recorder
        .bodies("/v1/traces")
        .iter()
        .flat_map(|body| {
            body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

fn span_named<'a>(spans: &'a [Value], name: &str) -> &'a Value {
    spans
        .iter()
        .find(|span| span["name"] == name)
        .unwrap_or_else(|| panic!("no span named {name}"))
}

fn text(value: &str) -> Value {
    json!({ "stringValue": value })
}

#[test]
fn sends_no_traces_when_tracing_is_off() {
    let recorder = run(layer(), || {
        let _span = tracing::info_span!("checkout").entered();
    });

    assert_eq!(spans(&recorder), Vec::<Value>::new());
}

/// Runs a `checkout` root span with a `query` and a `payment` child.
fn checkout_trace() -> Vec<Value> {
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("checkout", order_id = 7).entered();
        {
            let _query =
                tracing::info_span!("query", db.statement = "insert into orders").entered();
        }
        let _payment = tracing::info_span!("payment").entered();
    });

    assert_eq!(recorder.bodies("/v1/traces").len(), 1);
    spans(&recorder)
}

#[test]
fn sends_all_spans_of_a_trace_in_one_request() {
    assert_eq!(checkout_trace().len(), 3);
}

#[test]
fn child_spans_point_to_their_parent() {
    let spans = checkout_trace();
    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, "query");

    assert!(root["parentSpanId"].is_null());
    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(query["traceId"], root["traceId"]);
}

#[test]
fn spans_are_marked_as_sampled_and_timed() {
    let spans = checkout_trace();
    let root = span_named(&spans, "checkout");

    assert_eq!(root["flags"], 1);
    assert!(root["endTimeUnixNano"].as_u64() >= root["startTimeUnixNano"].as_u64());
}

#[test]
fn span_fields_become_attributes() {
    let spans = checkout_trace();

    assert_eq!(
        attribute(span_named(&spans, "checkout"), "order_id"),
        Some(&json!({ "intValue": 7 }))
    );
}

#[test]
fn root_spans_are_commands() {
    let spans = checkout_trace();
    let root = span_named(&spans, "checkout");

    assert_eq!(
        attribute(root, "flare.span_type"),
        Some(&text("rust_command"))
    );
    assert_eq!(
        attribute(root, "flare.entry_point.type"),
        Some(&text("cli"))
    );
    assert!(attribute(root, "process.command").is_some());
}

#[test]
fn query_spans_get_the_query_type() {
    let spans = checkout_trace();

    assert_eq!(
        attribute(span_named(&spans, "query"), "flare.span_type"),
        Some(&text("rust_query"))
    );
}

#[test]
fn other_child_spans_get_no_type() {
    let spans = checkout_trace();

    assert_eq!(
        attribute(span_named(&spans, "payment"), "flare.span_type"),
        None
    );
}

#[test]
fn reads_the_special_otel_fields() {
    let recorder = run_traced(1.0, layer(), || {
        let _request = tracing::info_span!(
            "request",
            otel.name = "GET /orders/{id}",
            otel.kind = "server",
            otel.status_code = "ok",
            http.request.method = "GET",
        )
        .entered();
    });

    let spans = spans(&recorder);
    let request = span_named(&spans, "GET /orders/{id}");
    assert_eq!(request["kind"], 2);
    assert_eq!(request["status"]["code"], 1);
    assert_eq!(
        attribute(request, "flare.span_type"),
        Some(&text("rust_request"))
    );
    assert_eq!(
        attribute(request, "flare.entry_point.type"),
        Some(&text("web"))
    );
    assert_eq!(attribute(request, "otel.kind"), None);
}

#[test]
fn request_traces_use_the_url_as_entry_point() {
    let recorder = run_traced(1.0, layer(), || {
        let _request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            url.full = "https://shop.test/orders",
        )
        .entered();
    });

    let spans = spans(&recorder);
    assert_eq!(
        attribute(&spans[0], "flare.entry_point.value"),
        Some(&text("https://shop.test/orders"))
    );
}

#[test]
fn other_traces_use_the_command_line_as_entry_point() {
    let recorder = run_traced(1.0, layer(), || {
        let _import = tracing::info_span!("import").entered();
    });

    let spans = spans(&recorder);
    assert_eq!(
        attribute(&spans[0], "flare.entry_point.value"),
        Some(&text(flareapp_core::command_line()))
    );
}

#[test]
fn an_explicit_span_type_wins() {
    let recorder = run_traced(1.0, layer(), || {
        let _job = tracing::info_span!("send mail", flare.span_type = "rust_job").entered();
    });

    let spans = spans(&recorder);
    assert_eq!(
        attribute(&spans[0], "flare.span_type"),
        Some(&text("rust_job"))
    );
}

#[test]
fn fields_recorded_later_become_attributes() {
    let recorder = run_traced(1.0, layer(), || {
        let span = tracing::info_span!("request", status = tracing::field::Empty);
        span.record("status", 200);
    });

    let spans = spans(&recorder);
    assert_eq!(
        attribute(&spans[0], "status"),
        Some(&json!({ "intValue": 200 }))
    );
}

#[test]
fn events_in_a_span_become_rust_log_span_events() {
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::info!(order_id = 7, "order placed");
    });

    let spans = spans(&recorder);
    let event = &spans[0]["events"][0];
    assert_eq!(event["name"], "Log entry");
    assert_eq!(
        attribute(event, "flare.span_event_type"),
        Some(&text("rust_log"))
    );
    assert_eq!(attribute(event, "log.message"), Some(&text("order placed")));
}

#[test]
fn error_events_mark_the_span_as_failed() {
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::error!("payment failed");
    });

    let spans = spans(&recorder);
    assert_eq!(
        spans[0]["status"],
        json!({ "code": 2, "message": "payment failed" })
    );
}

#[test]
fn an_explicit_status_is_not_overwritten_by_errors() {
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("checkout", otel.status_code = "ok").entered();
        tracing::error!("payment failed");
    });

    let spans = spans(&recorder);
    assert_eq!(spans[0]["status"]["code"], 1);
}

#[test]
fn logs_in_a_span_carry_its_trace_ids() {
    let recorder = run_traced(1.0, layer().send_logs(Level::INFO), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::info!("order placed");
    });

    let spans = spans(&recorder);
    let records = log_records(&recorder);
    assert_eq!(records[0]["traceId"], spans[0]["traceId"]);
    assert_eq!(records[0]["spanId"], spans[0]["spanId"]);
    assert_eq!(records[0]["flags"], 1);
}

#[test]
fn reports_in_a_span_become_exception_events() {
    let mut id = None;
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let client = flareapp_core::current().unwrap();
        let mut report = flareapp_core::Report::new(
            "my_app::PaymentFailed",
            "payment failed",
            std::panic::Location::caller(),
        );
        report.set_handled(false);
        id = client.send_report(report);
    });

    let spans = spans(&recorder);
    let event = &spans[0]["events"][0];
    assert_eq!(event["name"], "Exception - my_app::PaymentFailed");
    assert_eq!(
        attribute(event, "flare.span_event_type"),
        Some(&text("rust_exception"))
    );
    assert_eq!(
        attribute(event, "exception.handled"),
        Some(&json!({ "boolValue": false }))
    );
    assert_eq!(
        attribute(event, "exception.id"),
        Some(&text(&id.unwrap().to_string()))
    );
    assert_eq!(spans[0]["status"]["code"], 2);
}

#[test]
fn continues_the_trace_of_an_incoming_request() {
    let traceparent = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";
    let mut outgoing = None;

    let recorder = run_traced(0.0001, layer(), || {
        let root = tracing::info_span!("request");
        assert!(root.set_parent_from_traceparent(traceparent));
        let _root = root.entered();
        let _call = tracing::info_span!("call").entered();
        outgoing = current_traceparent();
    });

    let spans = spans(&recorder);
    let root = span_named(&spans, "request");
    let call = span_named(&spans, "call");
    assert_eq!(root["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
    assert_eq!(root["parentSpanId"], "051a2b3c4d5e6f70");
    assert_eq!(
        outgoing,
        Some(format!(
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-{}-01",
            call["spanId"].as_str().unwrap()
        ))
    );
}

#[test]
fn a_remote_parent_is_ignored_once_the_root_has_children() {
    let mut accepted = true;

    run_traced(1.0, layer(), || {
        let root = tracing::info_span!("request");
        let _call = tracing::info_span!(parent: &root, "call");
        accepted = root
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}

#[test]
fn an_unsampled_caller_turns_the_trace_off() {
    let traceparent = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-00";

    let recorder = run_traced(1.0, layer(), || {
        let root = tracing::info_span!("request");
        root.set_parent_from_traceparent(traceparent);
        let _root = root.entered();
    });

    assert_eq!(spans(&recorder), Vec::<Value>::new());
}

#[test]
fn keeps_at_most_1024_spans_per_trace() {
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("import").entered();
        for _ in 0..1100 {
            let _row = tracing::info_span!("row").entered();
        }
    });

    assert_eq!(spans(&recorder).len(), 1024);
}

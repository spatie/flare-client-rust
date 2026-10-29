use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use flareapp_core::{Config, Request, Response, Transport, TransportError};
use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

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
        tracing::info!(order_id = 7, paid = true, total = 9.5, "order placed");
        tracing::warn!(user = ?Some("ada"), "slow checkout");
    });

    let records = log_records(&recorder);
    assert_eq!(records.len(), 2);

    let placed = &records[0];
    assert_eq!(placed["body"], json!({ "stringValue": "order placed" }));
    assert_eq!(placed["severityNumber"], 9);
    assert_eq!(placed["severityText"], "INFO");
    assert_eq!(
        attribute(placed, "order_id"),
        Some(&json!({ "intValue": 7 }))
    );
    assert_eq!(
        attribute(placed, "paid"),
        Some(&json!({ "boolValue": true }))
    );
    assert_eq!(
        attribute(placed, "total"),
        Some(&json!({ "doubleValue": 9.5 }))
    );
    assert_eq!(
        attribute(placed, "tracing.target"),
        Some(&json!({ "stringValue": "flareapp_tracing::tests" }))
    );
    assert!(attribute(placed, "code.file.path").is_some());
    assert!(attribute(placed, "code.line.number").is_some());

    assert_eq!(records[1]["severityNumber"], 13);
    assert_eq!(
        attribute(&records[1], "user"),
        Some(&json!({ "stringValue": "Some(\"ada\")" }))
    );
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

#[test]
fn sends_all_spans_of_a_trace_in_one_request() {
    let recorder = run_traced(1.0, layer(), || {
        let _root = tracing::info_span!("checkout", order_id = 7).entered();
        {
            let _query =
                tracing::info_span!("Query - insert order", db.statement = "insert into orders")
                    .entered();
        }
        let _payment = tracing::info_span!("payment").entered();
    });

    assert_eq!(recorder.bodies("/v1/traces").len(), 1);
    let spans = spans(&recorder);
    assert_eq!(spans.len(), 3);

    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, "Query - insert order");
    let payment = span_named(&spans, "payment");

    assert!(root["parentSpanId"].is_null());
    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(payment["parentSpanId"], root["spanId"]);
    assert_eq!(query["traceId"], root["traceId"]);
    assert_eq!(root["flags"], 1);
    assert!(root["endTimeUnixNano"].as_u64() >= root["startTimeUnixNano"].as_u64());

    assert_eq!(
        attribute(root, "flare.span_type"),
        Some(&text("rust_command"))
    );
    assert_eq!(
        attribute(root, "flare.entry_point.type"),
        Some(&text("cli"))
    );
    assert!(attribute(root, "flare.entry_point.value").is_some());
    assert!(attribute(root, "process.command").is_some());
    assert_eq!(attribute(root, "order_id"), Some(&json!({ "intValue": 7 })));
    assert_eq!(
        attribute(query, "flare.span_type"),
        Some(&text("rust_query"))
    );
    assert_eq!(attribute(payment, "flare.span_type"), None);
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
fn events_in_a_span_become_span_events_and_carry_trace_ids() {
    let recorder = run_traced(1.0, layer().send_logs(Level::INFO), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::info!(order_id = 7, "order placed");
        tracing::error!("payment failed");
    });

    let spans = spans(&recorder);
    let root = &spans[0];
    let events = root["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["name"], "Log entry");
    assert_eq!(
        attribute(&events[0], "flare.span_event_type"),
        Some(&text("rust_log"))
    );
    assert_eq!(
        attribute(&events[0], "log.message"),
        Some(&text("order placed"))
    );
    assert_eq!(root["status"]["code"], 2);
    assert_eq!(root["status"]["message"], "payment failed");

    let records = log_records(&recorder);
    assert_eq!(records[0]["traceId"], root["traceId"]);
    assert_eq!(records[0]["spanId"], root["spanId"]);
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

//! Runs the `tracing` integration of Flare next to `tracing-opentelemetry` and
//! the processor, as Laravel for Rust does, and reads what the Flare client sent.

use opentelemetry::Context;
use opentelemetry::trace::{
    SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState, TracerProvider as _,
};
use serde_json::{Value, json};
use tracing_subscriber::layer::SubscriberExt;

use flareapp_core::test_support::{self, FakeTransport, json_attribute, span_named, string_value};

/// Runs `work` with a subscriber that has the OpenTelemetry layer, with the Flare
/// processor, and the Flare layer, which sends INFO logs. Every trace is sampled.
fn run<W: FnOnce()>(work: W) -> FakeTransport {
    run_sampled(1.0, work)
}

/// Like [`run`], with traces sampled at `sample_rate`.
fn run_sampled<W: FnOnce()>(sample_rate: f64, work: W) -> FakeTransport {
    test_support::run(
        |config| config.traces_sample_rate(sample_rate),
        || {
            let provider = flareapp_opentelemetry::tracer_provider();
            let subscriber = tracing_subscriber::registry()
                .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("laravel")))
                .with(flareapp_tracing::layer().send_logs(tracing::Level::INFO));

            tracing::subscriber::with_default(subscriber, work);
        },
    )
}

#[test]
fn the_flare_layer_sends_no_trace_of_its_own() {
    let transport = run(|| {
        let span = tracing::info_span!("request");
        let _entered = span.enter();
        tracing::info!("loading the user");
    });

    let spans = transport.spans();
    assert_eq!(transport.bodies("/v1/traces").len(), 1, "{spans:#?}");
    assert_eq!(spans.len(), 1, "{spans:#?}");
}

#[test]
fn a_log_line_gets_the_trace_of_its_opentelemetry_span() {
    let transport = run(|| {
        let span = tracing::info_span!("request");
        let _entered = span.enter();
        tracing::info!("loading the user");
    });

    let spans = transport.spans();
    let records = transport.log_records();
    assert_eq!(records.len(), 1, "{records:#?}");
    assert_eq!(records[0]["traceId"], spans[0]["traceId"]);
    assert_eq!(records[0]["spanId"], spans[0]["spanId"]);
}

#[test]
fn a_log_line_outside_a_span_has_no_trace() {
    let transport = run(|| tracing::info!("starting"));

    let records = transport.log_records();
    assert_eq!(records.len(), 1, "{records:#?}");
    assert_eq!(records[0].get("traceId"), None);
}

#[test]
fn a_report_becomes_an_exception_event_of_its_opentelemetry_span() {
    let transport = run(|| {
        let span = tracing::info_span!("request");
        let _entered = span.enter();
        test_support::report_error();
    });

    let spans = transport.spans();
    let events: Vec<&Value> = spans[0]["events"]
        .as_array()
        .map(|events| events.iter().collect())
        .unwrap_or_default();
    let exception = events
        .iter()
        .find(|event| {
            json_attribute(event, "flare.span_event_type") == Some(&string_value("exception"))
        })
        .unwrap_or_else(|| panic!("no exception event in {events:#?}"));
    assert_eq!(
        json_attribute(exception, "exception.type"),
        Some(&string_value("my_app::Failed"))
    );
    assert_eq!(
        json_attribute(exception, "exception.handled"),
        Some(&serde_json::json!({ "boolValue": true }))
    );
}

/// Returns the trace fields of a report: `traceId`, `spanId` and `traceSampled`.
fn trace_fields(report: &Value) -> (Option<&Value>, Option<&Value>, Option<&Value>) {
    (
        report.get("traceId"),
        report.get("spanId"),
        report.get("traceSampled"),
    )
}

#[test]
fn a_report_links_to_its_opentelemetry_span() {
    let transport = run(|| {
        let _request = tracing::info_span!("request").entered();
        let _query = tracing::info_span!("query").entered();
        test_support::report_error();
    });

    let spans = transport.spans();
    let query = span_named(&spans, "query");
    let report = &transport.bodies("/v1/errors")[0];
    assert_eq!(
        trace_fields(report),
        (
            Some(&query["traceId"]),
            Some(&query["spanId"]),
            Some(&json!(true))
        )
    );
}

#[test]
fn a_report_outside_a_span_has_no_trace() {
    let transport = run(test_support::report_error);

    let report = &transport.bodies("/v1/errors")[0];
    assert_eq!(trace_fields(report), (None, None, None));
}

#[test]
fn a_report_in_a_trace_that_is_not_sampled_says_so() {
    let transport = run_sampled(0.0, || {
        let _request = tracing::info_span!("request").entered();
        test_support::report_error();
    });

    let report = &transport.bodies("/v1/errors")[0];
    let (trace_id, span_id, sampled) = trace_fields(report);
    assert_eq!(transport.spans(), Vec::<Value>::new());
    assert!(trace_id.is_some());
    assert!(span_id.is_some());
    assert_eq!(sampled, Some(&json!(false)));
}

#[test]
fn a_report_in_a_context_with_only_a_remote_span_is_not_sampled() {
    let remote = SpanContext::new(
        TraceId::from_hex("5b8efaf69a4d3c2b1e0f6a7b8c9daebf").unwrap(),
        SpanId::from_hex("051a2b3c4d5e6f70").unwrap(),
        TraceFlags::SAMPLED,
        true,
        TraceState::default(),
    );
    let transport = run(|| {
        let _remote = Context::new().with_remote_span_context(remote).attach();
        test_support::report_error();
    });

    let report = &transport.bodies("/v1/errors")[0];
    assert_eq!(
        trace_fields(report),
        (
            Some(&json!("5b8efaf69a4d3c2b1e0f6a7b8c9daebf")),
            Some(&json!("051a2b3c4d5e6f70")),
            Some(&json!(false))
        )
    );
}

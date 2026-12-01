//! Runs the `tracing` integration of Flare next to `tracing-opentelemetry` and
//! the processor, as Laravel for Rust does, and reads what the Flare client sent.

use opentelemetry::trace::TracerProvider as _;
use serde_json::Value;
use tracing_subscriber::layer::SubscriberExt;

use flareapp_core::test_support::{self, FakeTransport, json_attribute, string_value};

/// Runs `work` with a subscriber that has the OpenTelemetry layer, with the Flare
/// processor, and the Flare layer, which sends INFO logs.
fn run<W: FnOnce()>(work: W) -> FakeTransport {
    test_support::run(
        |config| config.traces_sample_rate(1.0),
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

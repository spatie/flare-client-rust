//! Sends spans of the OpenTelemetry SDK through the processor to a fake
//! transport, and reads what the Flare client sent.

use opentelemetry::trace::{Span as _, SpanKind, TraceContextExt, Tracer, TracerProvider as _};
use opentelemetry::{Context, KeyValue};
use opentelemetry_sdk::trace::SdkTracerProvider;
use serde_json::Value;
use tracing_subscriber::layer::SubscriberExt;

use flareapp_core::test_support::{self, json_attribute, span_named, string_value};
use flareapp_opentelemetry::FlareSpanProcessor;

/// Returns the string value of the attribute `key` of a span in OTLP/JSON.
fn string(span: &Value, key: &str) -> Option<Value> {
    json_attribute(span, key).cloned()
}

/// Starts a server span, a child span and a grandchild span, and ends them from
/// the inside out, as a request with a query does.
fn request(provider: &SdkTracerProvider) {
    let tracer = provider.tracer("test");
    let request = tracer
        .span_builder("GET /users/{id}")
        .with_kind(SpanKind::Server)
        .with_attributes([
            KeyValue::new("http.request.method", "GET"),
            KeyValue::new("http.route", "/users/{id}"),
            KeyValue::new("url.path", "/users/7"),
        ])
        .start(&tracer);
    let request = Context::current_with_span(request);

    let mut query = tracer
        .span_builder("SELECT users")
        .with_kind(SpanKind::Client)
        .with_attributes([KeyValue::new("db.system.name", "sqlite")])
        .start_with_context(&tracer, &request);
    query.end();

    request.span().end();
}

#[test]
fn sends_the_spans_of_a_trace_together() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || request(&flareapp_opentelemetry::tracer_provider()),
    );

    let requests = transport.bodies("/v1/traces");
    let spans = transport.spans();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(spans.len(), 2, "{spans:#?}");

    let request = span_named(&spans, "GET /users/{id}");
    let query = span_named(&spans, "SELECT users");
    assert_eq!(query["parentSpanId"], request["spanId"]);
    assert_eq!(query["traceId"], request["traceId"]);
    assert_eq!(request["parentSpanId"], Value::Null);
}

#[test]
fn adds_the_span_types_and_the_entry_point_of_the_trace() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || request(&flareapp_opentelemetry::tracer_provider()),
    );

    let spans = transport.spans();
    let request = span_named(&spans, "GET /users/{id}");
    let query = span_named(&spans, "SELECT users");
    assert_eq!(
        string(request, "flare.span_type"),
        Some(string_value("request"))
    );
    assert_eq!(
        string(query, "flare.span_type"),
        Some(string_value("query"))
    );
    assert_eq!(
        string(request, "flare.entry_point.handler.identifier"),
        Some(string_value("GET /users/{id}"))
    );
    assert_eq!(string(query, "flare.entry_point.type"), None);
}

#[test]
fn waits_for_a_child_that_ends_after_its_root() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let provider = flareapp_opentelemetry::tracer_provider();
            let tracer = provider.tracer("test");
            let request = Context::current_with_span(tracer.start("request"));
            let mut background = tracer.start_with_context("background", &request);

            request.span().end();
            background.end();
        },
    );

    let spans = transport.spans();
    assert_eq!(transport.bodies("/v1/traces").len(), 1);
    assert_eq!(spans.len(), 2, "{spans:#?}");
}

#[test]
fn a_flush_sends_a_trace_whose_child_is_still_open() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let provider = flareapp_opentelemetry::tracer_provider();
            let tracer = provider.tracer("test");
            let request = Context::current_with_span(tracer.start("request"));
            let _background = tracer.start_with_context("background", &request);
            request.span().end();

            provider.force_flush().unwrap();
        },
    );

    let spans = transport.spans();
    assert_eq!(spans.len(), 1, "{spans:#?}");
    assert_eq!(spans[0]["name"], "request");
}

#[test]
fn sends_nothing_without_sampling() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(0.0),
        || request(&flareapp_opentelemetry::tracer_provider()),
    );

    assert_eq!(transport.spans(), Vec::<Value>::new());
}

#[test]
fn a_provider_of_the_app_keeps_its_own_sampler() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(0.0),
        || {
            let provider = SdkTracerProvider::builder()
                .with_span_processor(FlareSpanProcessor::new())
                .build();
            request(&provider);
        },
    );

    assert_eq!(transport.spans().len(), 2);
}

#[test]
fn sends_the_spans_of_tracing_opentelemetry() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let provider = flareapp_opentelemetry::tracer_provider();
            let layer = tracing_opentelemetry::layer().with_tracer(provider.tracer("laravel"));
            let subscriber = tracing_subscriber::registry().with(layer);

            tracing::subscriber::with_default(subscriber, || {
                let span = tracing::info_span!(
                    "command",
                    command = "import",
                    otel.name = "import",
                    flare.span_type = "command",
                );
                let _entered = span.enter();
                tracing::info!(rows = 3, "imported the rows");
            });
        },
    );

    let spans = transport.spans();
    let command = span_named(&spans, "import");
    assert_eq!(
        string(command, "process.command"),
        Some(string_value("import"))
    );
    assert_eq!(
        string(command, "flare.entry_point.type"),
        Some(string_value("cli"))
    );
    assert_eq!(
        command["events"][0]["name"], "imported the rows",
        "{command:#?}"
    );
    assert_eq!(
        json_attribute(&command["events"][0], "level"),
        Some(&string_value("INFO"))
    );
}

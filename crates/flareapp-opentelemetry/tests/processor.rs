//! Sends spans of the OpenTelemetry SDK through the processor to a fake
//! transport, and reads what the Flare client sent.

use std::time::Duration;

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
fn spans_of_a_scope_that_flare_maps_get_no_flare_attributes() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let processor = FlareSpanProcessor::new().scopes_mapped_by_flare(["test"]);
            let provider = SdkTracerProvider::builder()
                .with_span_processor(processor)
                .build();
            request(&provider);
        },
    );

    let spans = transport.spans();
    assert_eq!(spans.len(), 2, "{spans:#?}");
    for span in &spans {
        for key in [
            "flare.span_type",
            "flare.entry_point.type",
            "flare.entry_point.handler.identifier",
        ] {
            assert_eq!(string(span, key), None, "{key} in {span:#?}");
        }
    }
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
            let mut background = tracer.start_with_context("background", &request);
            request.span().end();

            provider.force_flush().unwrap();
            background.end();
        },
    );

    // The child ends after the flush, so the child goes out in a later request.
    let requests = transport.bodies("/v1/traces");
    let names: Vec<_> = requests
        .iter()
        .map(|body| &body["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["name"])
        .collect();
    assert_eq!(names, ["request", "background"], "{requests:#?}");
    let spans = transport.spans();
    let request = span_named(&spans, "request");
    let background = span_named(&spans, "background");
    assert_eq!(background["parentSpanId"], request["spanId"]);
}

#[test]
fn sends_a_child_that_ends_after_the_time_limit() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let provider = SdkTracerProvider::builder()
                .with_span_processor(FlareSpanProcessor::new().wait_for_open_spans(Duration::ZERO))
                .build();
            let tracer = provider.tracer("test");
            let request = Context::current_with_span(tracer.start("request"));
            let mut background = tracer.start_with_context("background", &request);
            request.span().end();

            background.end();
        },
    );

    let spans = transport.spans();
    assert_eq!(spans.len(), 2, "{spans:#?}");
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
fn sends_the_spans_under_their_instrumentation_scope() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let provider = flareapp_opentelemetry::tracer_provider();
            let framework = provider.tracer("laravel");
            let library = provider.tracer_with_scope(
                opentelemetry::InstrumentationScope::builder("sqlx")
                    .with_version("0.9.0")
                    .build(),
            );
            let request = Context::current_with_span(framework.start("request"));
            library.start_with_context("query", &request).end();

            request.span().end();
        },
    );

    // Both scopes are in the one request of the trace.
    let requests = transport.bodies("/v1/traces");
    assert_eq!(requests.len(), 1, "{requests:#?}");
    let entries = &requests[0]["resourceSpans"][0]["scopeSpans"];
    let mut scopes: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["scope"]["name"].as_str().unwrap(),
                entry["scope"]["version"].as_str().unwrap(),
                entry["spans"][0]["name"].as_str().unwrap(),
            )
        })
        .collect();
    scopes.sort_unstable();
    assert_eq!(
        scopes,
        [("laravel", "", "request"), ("sqlx", "0.9.0", "query")]
    );
}

/// Turns the `test.waited` attribute of a span into a child span, as a framework
/// integration does with the phases of a request.
fn waiting_span(span: &mut flareapp_otlp::Span) -> Vec<flareapp_otlp::Span> {
    let Some(index) = span
        .attributes
        .iter()
        .position(|attribute| attribute.key == "test.waited")
    else {
        return Vec::new();
    };
    span.attributes.remove(index);

    vec![flareapp_otlp::Span {
        start_time_unix_nano: span.start_time_unix_nano,
        end_time_unix_nano: span.end_time_unix_nano,
        ..flareapp_otlp::Span::new(
            flareapp_otlp::TraceId::random(),
            flareapp_otlp::SpanId::random(),
            "waiting",
            flareapp_otlp::SpanKind::Internal,
        )
    }]
}

#[test]
fn sends_the_extra_spans_in_the_trace_of_their_span() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let provider = SdkTracerProvider::builder()
                .with_span_processor(FlareSpanProcessor::new().enrich_spans(waiting_span))
                .build();
            let tracer = provider.tracer("test");
            tracer
                .span_builder("request")
                .with_attributes([KeyValue::new("test.waited", true)])
                .start(&tracer)
                .end();
        },
    );

    let spans = transport.spans();
    assert_eq!(transport.bodies("/v1/traces").len(), 1);
    assert_eq!(spans.len(), 2, "{spans:#?}");
    let request = span_named(&spans, "request");
    let waiting = span_named(&spans, "waiting");
    // The extra span is a span of the Flare client, not of the scope `test`.
    let scopes = &transport.bodies("/v1/traces")[0]["resourceSpans"][0]["scopeSpans"];
    assert_eq!(scopes[0]["scope"]["name"], "test");
    assert_eq!(scopes[0]["spans"][0]["name"], "request");
    assert_eq!(scopes[1]["spans"][0]["name"], "waiting");
    assert_ne!(scopes[1]["scope"]["name"], "test");
    assert_eq!(waiting["traceId"], request["traceId"]);
    assert_eq!(waiting["parentSpanId"], request["spanId"]);
    assert_eq!(waiting["flags"], request["flags"]);
    assert_eq!(string(request, "test.waited"), None);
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

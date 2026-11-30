//! The tracer provider of the app, and the Flare types of the spans of Laravel.

use opentelemetry_sdk::trace::SdkTracerProvider;

use flareapp_core::set_span_attribute;
use flareapp_opentelemetry::FlareSpanProcessor;
use flareapp_otlp::{AnyValue, Span, SpanKind, find_attribute};

/// Builds the tracer provider that Laravel sends its spans to. The provider
/// samples with the `traces_sample_rate` of the Flare client.
pub(crate) fn tracer_provider() -> SdkTracerProvider {
    SdkTracerProvider::builder()
        .with_span_processor(FlareSpanProcessor::new().map_spans(laravel_span))
        .with_sampler(flareapp_opentelemetry::sampler())
        .build()
}

/// The spans of Laravel that get a Flare type or a handler type.
enum LaravelSpan {
    /// The span of a console command. The span has a `command` field.
    Command,
    /// The span of a queued job, of kind `consumer`.
    Job,
}

/// Gives the spans of Laravel their Flare types and handler types.
///
/// OpenTelemetry has no span kind for a command, so the command span of Laravel
/// gets the Flare type `command`. The handler types are the names that
/// laravel-flare sends for PHP. The request span gets its handler type from
/// `flare.framework.name`, which the request middleware sets.
fn laravel_span(span: &mut Span) {
    let handler_type = match laravel_span_of(span) {
        Some(LaravelSpan::Command) => {
            set_span_attribute(span, "flare.span_type", "command");
            "laravel_command"
        }
        Some(LaravelSpan::Job) => "laravel_job",
        None => return,
    };

    set_span_attribute(span, "flare.entry_point.handler.type", handler_type);
}

/// Recognizes a span of Laravel by its `target`, the target of the `tracing`
/// span that `tracing-opentelemetry` sends as an attribute.
fn laravel_span_of(span: &Span) -> Option<LaravelSpan> {
    let target = find_attribute(&span.attributes, "target").and_then(AnyValue::as_str)?;

    match target {
        "laravel::console" if find_attribute(&span.attributes, "command").is_some() => {
            Some(LaravelSpan::Command)
        }
        "laravel::queue" if span.kind == SpanKind::Consumer => Some(LaravelSpan::Job),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use flareapp_otlp::{KeyValue, SpanId, TraceId};

    use super::*;

    fn span(kind: SpanKind, attributes: Vec<KeyValue>) -> Span {
        Span {
            attributes,
            ..Span::new(TraceId::random(), SpanId::random(), "import", kind)
        }
    }

    fn string(span: &Span, key: &str) -> Option<String> {
        find_attribute(&span.attributes, key)
            .and_then(AnyValue::as_str)
            .map(str::to_owned)
    }

    #[test]
    fn a_command_span_of_laravel_becomes_a_command() {
        let mut span = span(
            SpanKind::Internal,
            vec![
                KeyValue::new("target", "laravel::console"),
                KeyValue::new("command", "import"),
            ],
        );

        laravel_span(&mut span);

        assert_eq!(string(&span, "flare.span_type").as_deref(), Some("command"));
        assert_eq!(
            string(&span, "flare.entry_point.handler.type").as_deref(),
            Some("laravel_command")
        );
    }

    #[test]
    fn a_job_span_of_laravel_gets_the_job_handler_type() {
        let mut span = span(
            SpanKind::Consumer,
            vec![KeyValue::new("target", "laravel::queue")],
        );

        laravel_span(&mut span);

        assert_eq!(string(&span, "flare.span_type"), None);
        assert_eq!(
            string(&span, "flare.entry_point.handler.type").as_deref(),
            Some("laravel_job")
        );
    }

    #[test]
    fn other_spans_stay_as_they_are() {
        let mut span = span(
            SpanKind::Internal,
            vec![KeyValue::new("target", "my_app::orders")],
        );

        laravel_span(&mut span);

        assert_eq!(span.attributes.len(), 1);
    }
}

//! The tracer provider of the app.

use opentelemetry_sdk::trace::SdkTracerProvider;

use flareapp_opentelemetry::FlareSpanProcessor;
use flareapp_otlp::Span;

/// The instrumentation scope of the spans of Laravel.
pub(crate) const LARAVEL_SCOPE: &str = "laravel";

/// Builds the tracer provider that Laravel sends its spans to. The provider
/// samples with the `traces_sample_rate` of the Flare client, and adds data that
/// Laravel does not record, with [`enrich`].
///
/// The spans of Laravel go to Flare as Laravel records them, under the
/// instrumentation scope `laravel`. The processor adds no Flare attributes to
/// these spans. Flare recognizes the spans by that scope, and gives the command
/// spans and the job spans their Flare types.
pub(crate) fn tracer_provider() -> SdkTracerProvider {
    let processor = FlareSpanProcessor::new()
        .enrich_spans(enrich)
        .scopes_mapped_by_flare([LARAVEL_SCOPE]);

    SdkTracerProvider::builder()
        .with_span_processor(processor)
        .with_sampler(flareapp_opentelemetry::sampler())
        .build()
}

/// Adds data that Laravel does not record to a span that ended: the arguments of
/// the process on the command span, and the phase spans of a request span.
/// Returns the phase spans. The function also redacts the secrets in the URL and the
/// event names of a request span, like a password reset token.
///
/// The span keeps its name, its kind and the attributes of Laravel. While the
/// phase spans are off, the function returns no spans. See
/// [`PHASE_SPANS`](crate::phases::PHASE_SPANS).
fn enrich(span: &mut Span) -> Vec<Span> {
    crate::command::add_command_args(span);
    crate::redact::redact_request_span(span);

    if crate::phases::PHASE_SPANS {
        crate::phases::phase_spans(span)
    } else {
        Vec::new()
    }
}

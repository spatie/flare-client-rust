//! The tracer provider of the app.

use opentelemetry_sdk::trace::SdkTracerProvider;

use flareapp_opentelemetry::FlareSpanProcessor;

/// Builds the tracer provider that Laravel sends its spans to. The provider
/// samples with the `traces_sample_rate` of the Flare client, and adds the phase
/// spans to each request span.
///
/// The spans of Laravel go to Flare as Laravel records them, under the
/// instrumentation scope `laravel`. Flare recognizes the spans by that scope, and
/// gives the command spans and the job spans their Flare types.
pub(crate) fn tracer_provider() -> SdkTracerProvider {
    let processor = FlareSpanProcessor::new().add_spans(crate::phases::phase_spans);

    SdkTracerProvider::builder()
        .with_span_processor(processor)
        .with_sampler(flareapp_opentelemetry::sampler())
        .build()
}

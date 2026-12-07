//! The integration that owns the spans of the app.
//!
//! The `tracing` integration of Flare owns the spans by default, and sets its
//! [`SpanSource`] with [`set_layer_span_source`]. Another span pipeline, like the
//! OpenTelemetry bridge, takes the spans over with [`set_span_source`]. The
//! `tracing` integration then makes no spans of its own, because two span
//! pipelines send each trace twice.
//!
//! Log lines and error reports take their trace from the span source that owns
//! the spans, and the client gives each queued report to that span source, which
//! adds the report to the current span.

use std::sync::OnceLock;

use crate::client::QueuedReport;
use crate::log_line::TraceContext;

/// The functions of an integration that owns the spans. See
/// [`set_layer_span_source`] and [`set_span_source`].
///
/// The Flare integrations use this type. This type is not part of the public API.
#[derive(Debug, Clone, Copy)]
pub struct SpanSource {
    /// Returns the trace and the span of the code that runs now, or `None` when
    /// the code runs outside a span.
    pub current: fn() -> Option<TraceContext>,
    /// Adds a queued report to the span of the code that runs now, as an
    /// `exception` span event. The client calls this function on the thread that
    /// made the report, right after the client queued the report. A report that
    /// the `before_send` hook dropped, or that did not fit in the queue, does not
    /// reach this function.
    pub record_report: fn(QueuedReport),
}

/// The span source of the `tracing` integration of Flare, when that integration
/// set one.
static LAYER_SPAN_SOURCE: OnceLock<SpanSource> = OnceLock::new();

/// The span source that took the spans over from the `tracing` integration, when
/// an integration set one.
static SPAN_SOURCE: OnceLock<SpanSource> = OnceLock::new();

/// Sets the span source of the `tracing` integration of Flare. Only the first
/// call has an effect.
///
/// The Flare integrations use this function. This function is not part of the
/// public API.
pub fn set_layer_span_source(source: SpanSource) {
    let _ = LAYER_SPAN_SOURCE.set(source);
}

/// Sets the integration that takes the spans over from the `tracing` integration
/// of Flare. Only the first call has an effect.
///
/// The Flare integrations use this function. This function is not part of the
/// public API.
pub fn set_span_source(source: SpanSource) {
    let _ = SPAN_SOURCE.set(source);
}

/// Returns the span source that took the spans over from the `tracing`
/// integration of Flare, or `None` when the `tracing` integration owns the spans.
///
/// The Flare integrations use this function. This function is not part of the
/// public API.
pub fn span_source() -> Option<&'static SpanSource> {
    SPAN_SOURCE.get()
}

/// Returns the span source that owns the spans: the span source from
/// [`set_span_source`], and without one the span source of the `tracing`
/// integration. Returns `None` when neither is set.
pub(crate) fn owning_span_source() -> Option<&'static SpanSource> {
    span_source().or_else(|| LAYER_SPAN_SOURCE.get())
}

/// Returns the trace and the span of the code that runs now. Returns `None`
/// outside a trace, and when no integration set a span source.
///
/// Call this function on the thread that made the log line or the report,
/// because the current span belongs to that thread.
///
/// The Flare integrations use this function. This function is not part of the
/// public API.
pub fn current_trace() -> Option<TraceContext> {
    owning_span_source().and_then(|source| (source.current)())
}

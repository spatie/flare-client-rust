//! Gives the Flare client the current OpenTelemetry span, for log lines and error
//! reports. See `flareapp_core::SpanSource`.

use opentelemetry::trace::{Status, TraceContextExt as _};
use opentelemetry::{Context, KeyValue};

use flareapp_core::{QueuedReport, SpanSource, TraceContext};
use flareapp_otlp::{SpanId, TraceId};

/// Makes the current OpenTelemetry span the span of the log lines and the error
/// reports of Flare. The `tracing` integration of Flare then makes no spans of
/// its own.
pub(crate) fn register() {
    flareapp_core::set_span_source(SpanSource {
        current: current_trace_context,
        record_report,
    });
}

/// Returns the trace and the span of the current OpenTelemetry context.
///
/// Returns `None` outside a span, and when the context turns telemetry off, like
/// the `untraced` spans of Laravel for Rust do.
///
/// A context can hold only the remote parent of an incoming request, without a
/// span of this process. The Flare client does not send that remote span, so
/// the trace context is then not sampled.
fn current_trace_context() -> Option<TraceContext> {
    let context = Context::current();
    if context.is_telemetry_suppressed() {
        return None;
    }
    let span = context.span();
    let span_context = span.span_context();

    span_context.is_valid().then(|| TraceContext {
        trace_id: TraceId::from_bytes(span_context.trace_id().to_bytes()),
        span_id: SpanId::from_bytes(span_context.span_id().to_bytes()),
        sampled: span_context.is_sampled() && !span_context.is_remote(),
    })
}

/// Adds a queued report to the current OpenTelemetry span as an `exception` span
/// event, with the same attributes as the `tracing` integration of Flare. An
/// unhandled report, like a panic, also marks the span as failed.
fn record_report(report: QueuedReport) {
    let context = Context::current();
    let span = context.span();
    if !span.is_recording() {
        return;
    }

    let name = format!("Exception - {}", report.exception_class);
    span.add_event(
        name,
        vec![
            KeyValue::new("flare.span_event_type", "exception"),
            KeyValue::new("exception.type", report.exception_class),
            KeyValue::new("exception.message", report.message.clone()),
            KeyValue::new("exception.handled", report.handled),
            KeyValue::new("exception.id", report.id.to_string()),
        ],
    );
    if !report.handled {
        span.set_status(Status::error(report.message));
    }
}

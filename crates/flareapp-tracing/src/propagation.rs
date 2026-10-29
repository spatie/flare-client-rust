//! W3C `traceparent` headers: continuing a trace from an incoming request, and
//! passing the current trace on to outgoing requests.
//!
//! A `traceparent` looks like `00-{trace id}-{span id}-{flags}`, for example
//! `00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01`. Flag `01` means the
//! trace is sampled.

use tracing::Span;
use tracing_subscriber::Registry;
use tracing_subscriber::registry::LookupSpan;

use flareapp_core::Report;
use flareapp_otlp::{SpanId, TraceId};

use crate::spans::SpanData;

/// The parent span of an incoming request, read from its `traceparent` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RemoteParent {
    pub(crate) trace_id: TraceId,
    pub(crate) span_id: SpanId,
    pub(crate) sampled: bool,
}

/// Reads a `traceparent` header. Returns `None` when it isn't valid.
///
/// Versions above `00` may add parts at the end, as the W3C spec allows. Version
/// `ff` is invalid.
pub(crate) fn parse_traceparent(value: &str) -> Option<RemoteParent> {
    let mut parts = value.trim().split('-');
    let version = parts.next()?;
    let trace_id = TraceId::from_hex(parts.next()?)?;
    let span_id = SpanId::from_hex(parts.next()?)?;
    let flags = parts.next()?;
    let has_more_parts = parts.next().is_some();

    let is_valid_version = version.len() == 2
        && version != "ff"
        && version.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !is_valid_version || (version == "00" && has_more_parts) {
        return None;
    }

    if flags.len() != 2 {
        return None;
    }
    let flags = u8::from_str_radix(flags, 16).ok()?;

    Some(RemoteParent {
        trace_id,
        span_id,
        sampled: flags & 0x01 == 0x01,
    })
}

/// Writes a `traceparent` header.
///
/// The flags are `01` or `00` only. The W3C Level 2 random-id flag (`02`) would make
/// Flare's PHP client read the trace as not sampled.
pub(crate) fn format_traceparent(trace_id: TraceId, span_id: SpanId, sampled: bool) -> String {
    let flags = if sampled { "01" } else { "00" };
    format!("00-{trace_id}-{span_id}-{flags}")
}

/// Reads and writes the `traceparent` of a `tracing` span.
///
/// ```no_run
/// use flareapp_tracing::SpanExt;
///
/// let span = tracing::info_span!("request");
/// span.set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
/// ```
pub trait SpanExt {
    /// Continues the trace of an incoming request: the span becomes a child of the
    /// span in the `traceparent` header, and the caller's sampling decision wins.
    ///
    /// Call it right after creating the span, before it has children. Returns
    /// `false` when the header isn't valid, the span isn't the first span of its
    /// trace, or tracing is off.
    fn set_parent_from_traceparent(&self, traceparent: &str) -> bool;

    /// Returns the `traceparent` header to send with an outgoing request, so the
    /// receiving service continues this trace. `None` when tracing is off.
    fn traceparent(&self) -> Option<String>;
}

impl SpanExt for Span {
    fn set_parent_from_traceparent(&self, traceparent: &str) -> bool {
        let Some(parent) = parse_traceparent(traceparent) else {
            return false;
        };

        with_span_data(self, |data| data.set_remote_parent(&parent)).unwrap_or(false)
    }

    fn traceparent(&self) -> Option<String> {
        with_span_data(self, |data| {
            format_traceparent(data.trace_id, data.span_id, data.sampled)
        })
    }
}

/// Returns the `traceparent` header of the current span, for an outgoing request.
/// `None` when there is no current span or tracing is off.
pub fn current_traceparent() -> Option<String> {
    Span::current().traceparent()
}

/// Adds a report to the current span. Registered with
/// `flareapp_core::set_report_listener`.
pub(crate) fn record_report(report: &Report) {
    with_span_data(&Span::current(), |data| data.add_exception(report));
}

/// Runs `f` with the Flare data of a span.
///
/// Code outside the layer can't reach the layer's span data directly. `tracing`
/// lets it ask the current subscriber for its `Registry`, where that data lives.
/// This works with every subscriber built on `tracing_subscriber::registry()`.
fn with_span_data<R, F: FnOnce(&mut SpanData) -> R>(span: &Span, f: F) -> Option<R> {
    span.with_subscriber(|(id, dispatch)| {
        let registry = dispatch.downcast_ref::<Registry>()?;
        let span = registry.span(id)?;
        let mut extensions = span.extensions_mut();
        extensions.get_mut::<SpanData>().map(f)
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACEPARENT: &str = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";

    #[test]
    fn reads_a_traceparent() {
        let parent = parse_traceparent(TRACEPARENT).unwrap();

        assert_eq!(
            parent.trace_id.to_string(),
            "5b8efaf69a4d3c2b1e0f6a7b8c9daebf"
        );
        assert_eq!(parent.span_id.to_string(), "051a2b3c4d5e6f70");
        assert!(parent.sampled);
    }

    #[test]
    fn reads_the_sampled_flag_as_a_bit() {
        let unsampled = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-00";
        let random_and_sampled = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-03";

        assert!(!parse_traceparent(unsampled).unwrap().sampled);
        assert!(parse_traceparent(random_and_sampled).unwrap().sampled);
    }

    #[test]
    fn rejects_invalid_traceparents() {
        for invalid in [
            "",
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70",
            "ff-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01",
            "00-00000000000000000000000000000000-051a2b3c4d5e6f70-01",
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-0000000000000000-01",
            "00-5B8EFAF69A4D3C2B1E0F6A7B8C9DAEBF-051a2b3c4d5e6f70-01",
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-1",
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01-extra",
        ] {
            assert_eq!(parse_traceparent(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn accepts_extra_parts_in_future_versions() {
        let future = "01-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01-extra";

        assert!(parse_traceparent(future).is_some());
    }

    #[test]
    fn writes_a_traceparent() {
        let parent = parse_traceparent(TRACEPARENT).unwrap();

        assert_eq!(
            format_traceparent(parent.trace_id, parent.span_id, true),
            TRACEPARENT
        );
        assert!(format_traceparent(parent.trace_id, parent.span_id, false).ends_with("-00"));
    }
}

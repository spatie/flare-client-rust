//! W3C `traceparent` headers: continuing a trace from an incoming request, and
//! passing the current trace on to outgoing requests.
//!
//! A `traceparent` looks like `00-{trace id}-{span id}-{flags}`, for example
//! `00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01`. Flag `01` means the
//! trace is sampled.

use std::borrow::Cow;
use std::cell::RefCell;

use tracing::Span;
use tracing_subscriber::Registry;
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use flareapp_core::Report;
use flareapp_otlp::{AnyValue, KeyValue, SpanId, TraceId, parse_hex};

use crate::spans::{FLAG_SAMPLED, SpanData};

/// The parent span of an incoming request, read from its `traceparent` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RemoteParent {
    pub(crate) trace_id: TraceId,
    pub(crate) span_id: SpanId,
    pub(crate) sampled: bool,
}

/// Reads a `traceparent` header. Returns `None` when the header is not valid.
///
/// Versions above `00` can add parts at the end, as the W3C spec allows. Version
/// `ff` is invalid.
pub(crate) fn parse_traceparent(value: &str) -> Option<RemoteParent> {
    let mut parts = value.trim().split('-');
    let [version] = parse_hex(parts.next()?)?;
    let trace_id = TraceId::from_hex(parts.next()?)?;
    let span_id = SpanId::from_hex(parts.next()?)?;
    let [flags] = parse_hex(parts.next()?)?;
    let has_more_parts = parts.next().is_some();

    if version == 0xff || (version == 0 && has_more_parts) {
        return None;
    }

    Some(RemoteParent {
        trace_id,
        span_id,
        sampled: u32::from(flags) & FLAG_SAMPLED == FLAG_SAMPLED,
    })
}

/// Writes a `traceparent` header.
///
/// The flags are `01` or `00` only. The W3C Level 2 random-id flag (`02`) makes
/// Flare's PHP client read the trace as not sampled.
pub(crate) fn format_traceparent(trace_id: TraceId, span_id: SpanId, sampled: bool) -> String {
    let flags = if sampled { "01" } else { "00" };

    format!("00-{trace_id}-{span_id}-{flags}")
}

/// Adds what `tracing` spans cannot do on their own: reading and writing the
/// `traceparent`, and attributes whose names are only known while the app runs.
///
/// # Examples
///
/// ```no_run
/// use flareapp_tracing::SpanExt;
///
/// let span = tracing::info_span!("request");
/// span.set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
/// span.set_attribute("http.request.header.accept", "text/html");
/// ```
///
/// Only `tracing::Span` implements this trait. The trait is sealed, so a new
/// method in this trait does not break code outside this crate.
pub trait SpanExt: sealed::Sealed {
    /// Continues the trace of an incoming request: the span becomes a child of the
    /// span in the `traceparent` header, and the sampling decision of the caller
    /// wins.
    ///
    /// Call this method right after you create the span, before the span has
    /// children. Returns `false` when the header is not valid, when the span is
    /// not the first span of its trace, or when tracing is off.
    fn set_parent_from_traceparent(&self, traceparent: &str) -> bool;

    /// Returns the `traceparent` header to send with an outgoing request, so the
    /// receiving service continues this trace. Returns `None` when tracing is off.
    fn traceparent(&self) -> Option<String>;

    /// Sets an attribute on the span that the Flare client sends, or replaces the
    /// attribute when the span already has one with that key.
    ///
    /// A `tracing` span only takes fields with names that are fixed when the code
    /// compiles. Use this for other names, like one attribute per request header.
    /// Does nothing when the span is not sent.
    fn set_attribute<K, V>(&self, key: K, value: V)
    where
        K: Into<Cow<'static, str>>,
        V: Into<AnyValue>;

    /// Marks the span as failed and adds an `exception` event with the error's
    /// type and message. Flare shows the event on the span in the trace.
    ///
    /// Use this method for an error that the code of the span caught, like a
    /// failed database query. This method sends no error report. Use
    /// `flareapp::report_error` for that. Does nothing when the span is not sent.
    fn record_error(&self, exception_type: &str, message: &str);

    /// Returns `true` when Flare keeps the details of the span, like its
    /// attributes. Use this method to skip the work for attributes that Flare
    /// drops.
    ///
    /// Returns `false` when the Flare client does not trace the span. That is the
    /// case without the Flare layer, without a running Flare client, and when
    /// `traces_sample_rate` is 0. It is also the case for a span below the level
    /// of [`FlareLayer::spans`](crate::FlareLayer::spans), and for a child span in
    /// a trace that is not sampled. A root span keeps its details also when it is
    /// not sampled, because a `traceparent` can still turn sampling on.
    fn is_recorded(&self) -> bool;
}

pub(crate) mod sealed {
    /// Stops code outside this crate from implementing [`SpanExt`](super::SpanExt).
    pub trait Sealed {}

    impl Sealed for tracing::Span {}
}

impl SpanExt for Span {
    fn set_parent_from_traceparent(&self, traceparent: &str) -> bool {
        let Some(parent) = parse_traceparent(traceparent) else {
            return false;
        };

        with_span_data(self, |data| data.set_remote_parent(&parent)).unwrap_or(false)
    }

    fn traceparent(&self) -> Option<String> {
        read_closest_span_data(self, |data| {
            format_traceparent(data.trace_id, data.span_id, data.sampled)
        })
    }

    fn set_attribute<K, V>(&self, key: K, value: V)
    where
        K: Into<Cow<'static, str>>,
        V: Into<AnyValue>,
    {
        let attribute = KeyValue::new(key, value);
        with_span_data(self, |data| data.set_attribute(attribute));
    }

    fn record_error(&self, exception_type: &str, message: &str) {
        with_span_data(self, |data| data.add_error(exception_type, message));
    }

    fn is_recorded(&self) -> bool {
        with_span_data(self, |data| data.is_recording()).unwrap_or(false)
    }
}

/// Returns the `traceparent` header of the current span, for an outgoing request.
/// Returns `None` when there is no current span, or when tracing is off.
///
/// Use this function with an HTTP client that has no Flare integration. The
/// service that gets the request then continues the trace.
///
/// # Examples
///
/// ```
/// let mut headers = Vec::new();
/// if let Some(traceparent) = flareapp_tracing::current_traceparent() {
///     headers.push(("traceparent", traceparent));
/// }
/// ```
pub fn current_traceparent() -> Option<String> {
    Span::current().traceparent()
}

/// Tells the layer that `span`, a query span of `flareapp-sqlx`, runs `sql`.
/// When sqlx logs its event for that query, the layer creates no second span, and
/// links the log line of the event to `span`. Not part of the public API.
///
/// The layer compares `sql` without leading and trailing whitespace, the same
/// way it reads the SQL of the sqlx event.
///
/// `flareapp-sqlx` does not enter its query span. The SQLite driver of sqlx gives
/// a copy of the current span to its own background thread. An entered query
/// span then closes too late, when that background thread drops its copy. So the
/// sqlx event arrives in the parent span of `span`, and the layer looks for the
/// SQL there.
#[doc(hidden)]
pub fn expect_sqlx_event(span: &Span, sql: &str) {
    with_registry_span(span, |span| {
        let span_id = span.extensions().get::<SpanData>()?.span_id;
        let parent = span
            .scope()
            .skip(1)
            .find(|span| span.extensions().get::<SpanData>().is_some())?;
        parent
            .extensions_mut()
            .get_mut::<SpanData>()?
            .expect_query(sql.trim().to_owned(), span_id);

        Some(())
    });
}

/// The data of a report that a span needs to add an `exception` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Exception {
    pub(crate) class: String,
    pub(crate) message: String,
    pub(crate) handled: bool,
    pub(crate) id: String,
}

impl From<&Report> for Exception {
    fn from(report: &Report) -> Self {
        Self {
            class: report.exception_class().to_owned(),
            message: report.message().to_owned(),
            handled: report.handled(),
            id: report.id().to_string(),
        }
    }
}

thread_local! {
    /// The reports that [`record_report`] kept on this thread, or `None` when no
    /// capture is running on this thread.
    ///
    /// The layer sends the report of an `error!` event from inside `on_event`.
    /// In that place, `tracing` gives no subscriber to nested calls such as
    /// [`Span::current`]. So [`record_report`] cannot find a span. [`record_report`] stores the
    /// report in this value, and the layer adds the report to the span later.
    /// See [`capture_reports`].
    static CAPTURED: RefCell<Option<Vec<Exception>>> = const { RefCell::new(None) };
}

/// Restores the previous value of [`CAPTURED`] when the guard is dropped. The
/// restore also happens when the code in between panics.
struct CaptureGuard(Option<Vec<Exception>>);

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        with_captured(|captured| *captured = self.0.take());
    }
}

/// Runs `f` with the value of [`CAPTURED`] on this thread.
///
/// Returns `None` when the thread is shutting down and [`CAPTURED`] is already
/// gone. Returns `None` also when another call on this thread already borrows
/// [`CAPTURED`]. A layer callback must not panic, so this function does not use
/// `LocalKey::with`, which panics when the thread-local value is gone.
fn with_captured<R, F: FnOnce(&mut Option<Vec<Exception>>) -> R>(f: F) -> Option<R> {
    CAPTURED
        .try_with(|captured| {
            captured
                .try_borrow_mut()
                .ok()
                .map(|mut captured| f(&mut captured))
        })
        .ok()
        .flatten()
}

/// Runs `f` and returns the reports that `f` made on this thread.
///
/// While `f` runs, [`record_report`] does not add the reports to a span. The caller
/// adds them, because the caller knows which span owns the reports.
///
/// A nested call is safe. The inner call returns the reports of its own `f`. The
/// outer call does not see these reports.
pub(crate) fn capture_reports<F: FnOnce()>(f: F) -> Vec<Exception> {
    let previous = with_captured(|captured| captured.replace(Vec::new())).flatten();
    let guard = CaptureGuard(previous);

    f();

    let reports = with_captured(Option::take).flatten().unwrap_or_default();
    drop(guard);

    reports
}

/// Adds a report as an `exception` event to the closest traced span.
/// [`layer`](crate::layer) registers this function with
/// `flareapp_core::set_report_listener`.
///
/// While [`capture_reports`] runs on this thread, this function does not look for a
/// span. This function only stores the report, and the caller of [`capture_reports`] adds the
/// report to the span.
pub(crate) fn record_report(report: &Report) {
    let mut exception = Some(Exception::from(report));
    with_captured(|captured| {
        if let Some(reports) = captured {
            reports.extend(exception.take());
        }
    });

    if let Some(exception) = exception {
        with_closest_span_data(&Span::current(), |data| data.add_exception(&exception));
    }
}

/// Runs `f` with the registry entry of `span`, where the layer keeps its data.
/// Returns `None` when the subscriber of the span has no `Registry`, or when the
/// registry does not know the span.
///
/// Code outside the layer cannot reach the span data of the layer directly.
/// `tracing` lets it ask the subscriber of the span for its `Registry`, where that
/// data lives. This works with every subscriber built on
/// `tracing_subscriber::registry()`.
fn with_registry_span<R, F>(span: &Span, f: F) -> Option<R>
where
    F: for<'a> FnOnce(SpanRef<'a, Registry>) -> Option<R>,
{
    span.with_subscriber(|(id, dispatch)| f(dispatch.downcast_ref::<Registry>()?.span(id)?))
        .flatten()
}

/// Runs `f` with the data that the layer keeps on `span`. Returns `None` when
/// `span` has no data.
fn with_span_data<R, F: FnOnce(&mut SpanData) -> R>(span: &Span, f: F) -> Option<R> {
    with_registry_span(span, |span| {
        span.extensions_mut().get_mut::<SpanData>().map(f)
    })
}

/// Like [`with_span_data`], but a span without Flare data hands over to its
/// closest parent span with data. A span below the level of
/// [`FlareLayer::spans`](crate::FlareLayer::spans) has no data, so a report or an
/// outgoing request inside it belongs to that parent.
fn with_closest_span_data<R, F: FnOnce(&mut SpanData) -> R>(span: &Span, f: F) -> Option<R> {
    with_registry_span(span, |span| {
        let span = span
            .scope()
            .find(|span| span.extensions().get::<SpanData>().is_some())?;

        span.extensions_mut().get_mut::<SpanData>().map(f)
    })
}

/// Like [`with_closest_span_data`], but `f` only reads the data. This takes a read
/// lock, so other threads can read the same span at the same time.
fn read_closest_span_data<R, F: Fn(&SpanData) -> R>(span: &Span, f: F) -> Option<R> {
    with_registry_span(span, |span| {
        span.scope()
            .find_map(|span| span.extensions().get::<SpanData>().map(&f))
    })
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::prelude::*;

    use flareapp_core::test_support;

    use super::*;

    const TRACEPARENT: &str = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";

    /// Starts the Flare client with `sample_rate` and the Flare layer, and returns
    /// `true` when the layer records a new root span.
    fn root_span_is_recorded(sample_rate: f64) -> bool {
        let mut recorded = false;
        test_support::run(
            |config| config.traces_sample_rate(sample_rate),
            || {
                let subscriber = tracing_subscriber::registry().with(crate::layer());
                tracing::subscriber::with_default(subscriber, || {
                    recorded = tracing::info_span!("request").is_recorded();
                });
            },
        );

        recorded
    }

    #[test]
    fn traced_spans_are_recorded() {
        assert!(root_span_is_recorded(1.0));
    }

    #[test]
    fn root_spans_that_are_not_sampled_are_recorded() {
        assert!(root_span_is_recorded(f64::MIN_POSITIVE));
    }

    #[test]
    fn spans_are_not_recorded_when_the_sample_rate_is_0() {
        assert!(!root_span_is_recorded(0.0));
    }

    #[test]
    fn spans_without_the_flare_layer_are_not_recorded() {
        let recorded = tracing::subscriber::with_default(tracing_subscriber::registry(), || {
            tracing::info_span!("request").is_recorded()
        });

        assert!(!recorded);
    }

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

    fn assert_rejected(traceparent: &str) {
        assert_eq!(parse_traceparent(traceparent), None, "{traceparent}");
    }

    #[test]
    fn rejects_an_empty_traceparent() {
        assert_rejected("");
    }

    #[test]
    fn rejects_a_traceparent_without_flags() {
        assert_rejected("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70");
    }

    #[test]
    fn rejects_version_ff() {
        assert_rejected("ff-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    }

    #[test]
    fn rejects_an_all_zero_trace_id() {
        assert_rejected("00-00000000000000000000000000000000-051a2b3c4d5e6f70-01");
    }

    #[test]
    fn rejects_an_all_zero_span_id() {
        assert_rejected("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-0000000000000000-01");
    }

    #[test]
    fn rejects_an_uppercase_trace_id() {
        assert_rejected("00-5B8EFAF69A4D3C2B1E0F6A7B8C9DAEBF-051a2b3c4d5e6f70-01");
    }

    #[test]
    fn rejects_an_uppercase_version() {
        assert_rejected("0A-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    }

    #[test]
    fn rejects_uppercase_flags() {
        assert_rejected("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-0A");
    }

    #[test]
    fn rejects_flags_with_a_plus_sign() {
        assert_rejected("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-+1");
    }

    #[test]
    fn rejects_flags_with_one_digit() {
        assert_rejected("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-1");
    }

    #[test]
    fn rejects_extra_parts_in_version_00() {
        assert_rejected("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01-extra");
    }

    #[test]
    fn accepts_extra_parts_in_future_versions() {
        let future = "01-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01-extra";

        let parent = parse_traceparent(future);
        assert!(parent.is_some(), "{parent:?}");
    }

    #[test]
    fn writes_the_sampled_flag() {
        let parent = parse_traceparent(TRACEPARENT).unwrap();

        assert_eq!(
            format_traceparent(parent.trace_id, parent.span_id, true),
            TRACEPARENT
        );
    }

    #[test]
    fn writes_the_unsampled_flag() {
        let parent = parse_traceparent(TRACEPARENT).unwrap();

        assert!(format_traceparent(parent.trace_id, parent.span_id, false).ends_with("-00"));
    }
}

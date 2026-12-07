//! Adds error reports as `exception` events to spans.
//!
//! [`layer`](crate::layer) registers [`record_report`] with
//! `flareapp_core::set_layer_span_source`. `flareapp-core` then calls
//! [`record_report`] for each report that the Flare client queued. The layer
//! sends the reports of `error!` events itself, inside [`capture_reports`], and
//! adds these reports to the span of the event.

use std::cell::RefCell;

use tracing::Span;

use flareapp_core::QueuedReport;

use crate::propagation::with_closest_span_data;

/// The data of a report that a span needs to add an `exception` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Exception {
    pub(crate) class: String,
    pub(crate) message: String,
    pub(crate) handled: bool,
    pub(crate) id: String,
}

impl From<QueuedReport> for Exception {
    fn from(report: QueuedReport) -> Self {
        Self {
            class: report.exception_class,
            message: report.message,
            handled: report.handled,
            id: report.id.to_string(),
        }
    }
}

thread_local! {
    /// The reports that [`record_report`] kept on this thread, or `None` when no
    /// capture is running on this thread.
    ///
    /// The layer sends the report of an `error!` event from inside `on_event`.
    /// In that place, [`Span::current`] does not return the span of the event.
    /// With a subscriber from `with_default`, [`Span::current`] returns no span.
    /// With a global subscriber, [`Span::current`] can return the current span of
    /// the thread, and not the parent of the event. So [`record_report`] stores the
    /// report in this value, and the layer adds the report to the span of the
    /// event later. See [`capture_reports`].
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
/// `flareapp_core::set_layer_span_source`.
///
/// While [`capture_reports`] runs on this thread, this function does not look for
/// a span. This function only stores the report, and the caller of
/// [`capture_reports`] adds the report to the span.
pub(crate) fn record_report(report: QueuedReport) {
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

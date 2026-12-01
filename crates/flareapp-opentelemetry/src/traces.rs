//! Keeps the spans of each trace together until the trace is complete.
//!
//! Flare joins the spans of one trace across requests. Still, the processor keeps
//! the spans of a trace together when the processor can, so a trace usually takes
//! one request. The OpenTelemetry SDK calls the processor when a span starts and
//! when a span ends, in any order across threads. [`Traces`] counts the open spans
//! of each trace, and gives back the spans of a trace when the last open span
//! ends. A span that ends after the other spans of its trace went out still goes
//! out, in a later request.

use std::collections::{HashMap, VecDeque};
use std::mem;
use std::time::{Duration, Instant};

use flareapp_core::MAX_SPANS_PER_TRACE;
use flareapp_otlp::{Span, TraceId};

/// The spans of the traces that are not complete yet.
#[derive(Debug, Default)]
pub(crate) struct Traces {
    pending: HashMap<TraceId, PendingTrace>,
    /// When to stop waiting for the open spans of a trace, oldest first. See
    /// [`PendingTrace::deadline`].
    deadlines: VecDeque<(Instant, TraceId)>,
}

/// The spans of one trace that ended and wait to go out, and the number of spans
/// of the trace that are still open.
///
/// The entry stays while a span of the trace is open, also after spans of the
/// trace went out. So the processor keeps counting the spans of the trace for
/// [`MAX_SPANS_PER_TRACE`].
#[derive(Debug, Default)]
struct PendingTrace {
    open: usize,
    spans: Vec<Span>,
    /// How many spans of the trace went out already.
    sent: usize,
    /// `true` when the first span of the trace in this process ended. From then
    /// on, the spans that ended can go out before the open spans end.
    local_root_ended: bool,
    /// When the spans that ended go out, also when spans of the trace are still
    /// open. `None` when no time limit runs. The time limit starts when the local
    /// root ends, and again when a span ends after the spans of the trace went
    /// out.
    deadline: Option<Instant>,
}

impl PendingTrace {
    /// Takes out the spans that ended, to send them, and stops the time limit.
    /// Returns `None` when no span waits.
    fn take_spans(&mut self) -> Option<Vec<Span>> {
        self.deadline = None;
        self.sent += self.spans.len();

        (!self.spans.is_empty()).then(|| mem::take(&mut self.spans))
    }
}

impl Traces {
    /// Counts a span of the trace `trace_id` that started.
    pub(crate) fn start(&mut self, trace_id: TraceId) {
        self.pending.entry(trace_id).or_default().open += 1;
    }

    /// Adds a span that ended, with the `extra` spans that the processor made from
    /// the span, and returns the spans that are ready to send: one list for each
    /// trace.
    ///
    /// The spans of a trace are ready when the last open span of the trace ends.
    /// The spans are also ready when the local root of the trace ended longer than
    /// `wait` ago, also when spans of the trace are still open. A span that ends
    /// after that is ready when the last open span ends, or `wait` after the span
    /// ended. The `extra` spans never started in the SDK, so they do not count as
    /// open spans.
    ///
    /// The span is dropped when the trace already has [`MAX_SPANS_PER_TRACE`]
    /// spans. The count includes the spans of the trace that went out, for as
    /// long as a span of the trace is open. A local root is always kept, because
    /// the other spans need their root. The `extra` spans go only with their
    /// span, as far as the limit allows.
    pub(crate) fn end(
        &mut self,
        span: Span,
        extra: Vec<Span>,
        is_local_root: bool,
        now: Instant,
        wait: Duration,
    ) -> Vec<Vec<Span>> {
        let mut ready = self.expired(now);
        let trace_id = span.trace_id;
        let trace = self.pending.entry(trace_id).or_default();

        trace.open = trace.open.saturating_sub(1);
        trace.local_root_ended |= is_local_root;
        // Until the local root ends, one place stays free for the local root.
        let limit = if trace.local_root_ended {
            MAX_SPANS_PER_TRACE
        } else {
            MAX_SPANS_PER_TRACE - 1
        };
        let kept = trace.sent + trace.spans.len();
        if is_local_root || kept < limit {
            trace.spans.push(span);
            let room = limit.saturating_sub(kept + 1);
            trace.spans.extend(extra.into_iter().take(room));
        }

        if trace.open == 0 {
            if let Some(spans) = self
                .pending
                .remove(&trace_id)
                .and_then(|mut trace| trace.take_spans())
            {
                ready.push(spans);
            }
        } else if trace.local_root_ended && trace.deadline.is_none() {
            let deadline = now + wait;
            trace.deadline = Some(deadline);
            self.deadlines.push_back((deadline, trace_id));
        }

        ready
    }

    /// Takes out the spans of the traces whose local root ended, also when spans
    /// of these traces are still open. A flush or a shutdown of the provider calls
    /// this function, because the open spans can end too late.
    ///
    /// The traces stay pending while their spans are open, so a span that ends
    /// after the flush still goes out.
    pub(crate) fn take_ended(&mut self) -> Vec<Vec<Span>> {
        self.deadlines.clear();

        self.pending
            .values_mut()
            .filter(|trace| trace.local_root_ended)
            .filter_map(PendingTrace::take_spans)
            .collect()
    }

    /// Takes out the ended spans of every trace, also of a trace whose local root
    /// did not end. A shutdown of the provider calls this function, because the
    /// open spans of these traces do not end in time.
    pub(crate) fn take_all(&mut self) -> Vec<Vec<Span>> {
        self.deadlines.clear();

        self.pending
            .values_mut()
            .filter_map(PendingTrace::take_spans)
            .collect()
    }

    /// Takes out the spans of the traces whose time limit passed. The traces stay
    /// pending, because spans of these traces are still open.
    fn expired(&mut self, now: Instant) -> Vec<Vec<Span>> {
        let mut expired = Vec::new();

        while let Some(&(deadline, trace_id)) = self.deadlines.front() {
            if deadline > now {
                break;
            }
            self.deadlines.pop_front();

            // The trace can be gone already, because its last open span ended. A
            // new trace with the same id then has its own time limit.
            if let Some(trace) = self.pending.get_mut(&trace_id)
                && trace.deadline == Some(deadline)
            {
                expired.extend(trace.take_spans());
            }
        }

        expired
    }

    /// Returns the number of traces that wait for spans.
    #[cfg(test)]
    fn pending_count(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use flareapp_otlp::{SpanId, SpanKind};

    use super::*;

    const WAIT: Duration = Duration::from_secs(2);

    fn span(trace_id: TraceId, name: &'static str) -> Span {
        Span::new(trace_id, SpanId::random(), name, SpanKind::Internal)
    }

    fn names(traces: &[Vec<Span>]) -> Vec<Vec<&str>> {
        traces
            .iter()
            .map(|spans| spans.iter().map(|span| span.name.as_ref()).collect())
            .collect()
    }

    /// Returns the traces of the time limits that passed at `now`. A span of
    /// another trace ends, because the processor checks the time limits then.
    fn expired_at(traces: &mut Traces, now: Instant) -> Vec<Vec<Span>> {
        let other = TraceId::random();
        traces.start(other);
        let mut ready = traces.end(span(other, "other"), Vec::new(), true, now, WAIT);
        ready.pop();

        ready
    }

    #[test]
    fn a_trace_is_ready_when_its_last_open_span_ends() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);

        let after_child = traces.end(span(trace_id, "child"), Vec::new(), false, now, WAIT);
        let after_root = traces.end(span(trace_id, "root"), Vec::new(), true, now, WAIT);

        assert_eq!(after_child, Vec::<Vec<Span>>::new());
        assert_eq!(names(&after_root), [["child", "root"]]);
        assert_eq!(traces.pending_count(), 0);
    }

    #[test]
    fn a_child_can_end_after_its_root() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);

        let after_root = traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        let after_child = traces.end(span(trace_id, "background"), Vec::new(), false, now, WAIT);

        assert_eq!(after_root, Vec::<Vec<Span>>::new());
        assert_eq!(names(&after_child), [["request", "background"]]);
    }

    #[test]
    fn a_trace_with_an_open_span_goes_out_after_the_time_limit() {
        let mut traces = Traces::default();
        let waiting = TraceId::random();
        let now = Instant::now();
        traces.start(waiting);
        traces.start(waiting);
        traces.end(span(waiting, "request"), Vec::new(), true, now, WAIT);

        assert_eq!(names(&expired_at(&mut traces, now + WAIT)), [["request"]]);
        assert_eq!(traces.pending_count(), 1);
    }

    #[test]
    fn a_span_that_ends_after_a_flush_goes_out_with_its_extra_spans() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);
        traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        traces.take_ended();

        let extra = vec![span(trace_id, "phase")];
        let late = traces.end(span(trace_id, "background"), extra, false, now, WAIT);

        assert_eq!(names(&late), [["background", "phase"]]);
        assert_eq!(traces.pending_count(), 0);
    }

    #[test]
    fn late_spans_go_out_together_after_the_time_limit() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        for _ in 0..4 {
            traces.start(trace_id);
        }
        traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        let first = expired_at(&mut traces, now + WAIT);
        let late = now + WAIT + Duration::from_secs(1);

        let after_late = [
            traces.end(span(trace_id, "one"), Vec::new(), false, late, WAIT),
            traces.end(span(trace_id, "two"), Vec::new(), false, late, WAIT),
        ];
        let second = expired_at(&mut traces, late + WAIT);

        assert_eq!(names(&first), [["request"]]);
        assert_eq!(after_late, [Vec::<Vec<Span>>::new(), Vec::new()]);
        assert_eq!(names(&second), [["one", "two"]]);
        assert_eq!(traces.pending_count(), 1);
    }

    #[test]
    fn a_span_that_starts_after_its_trace_went_out_goes_out() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        traces.start(trace_id);
        traces.start(trace_id);

        let after_child = traces.end(span(trace_id, "query"), Vec::new(), false, now, WAIT);
        let after_task = traces.end(span(trace_id, "task"), Vec::new(), false, now, WAIT);

        assert_eq!(after_child, Vec::<Vec<Span>>::new());
        assert_eq!(names(&after_task), [["query", "task"]]);
        assert_eq!(traces.pending_count(), 0);
    }

    #[test]
    fn a_new_trace_with_the_same_id_keeps_its_own_time_limit() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);
        traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        traces.end(span(trace_id, "background"), Vec::new(), false, now, WAIT);
        let later = now + Duration::from_secs(1);
        traces.start(trace_id);
        traces.start(trace_id);
        traces.end(span(trace_id, "retry"), Vec::new(), true, later, WAIT);

        assert_eq!(expired_at(&mut traces, now + WAIT), Vec::<Vec<Span>>::new());
        assert_eq!(names(&expired_at(&mut traces, later + WAIT)), [["retry"]]);
    }

    #[test]
    fn extra_spans_go_with_their_span_and_are_not_open_spans() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);

        let extra = vec![span(trace_id, "routing"), span(trace_id, "response")];
        let after_root = traces.end(span(trace_id, "request"), extra, true, now, WAIT);
        let after_child = traces.end(span(trace_id, "query"), Vec::new(), false, now, WAIT);

        assert_eq!(after_root, Vec::<Vec<Span>>::new());
        assert_eq!(
            names(&after_child),
            [["request", "routing", "response", "query"]]
        );
    }

    #[test]
    fn a_flush_takes_only_traces_whose_root_ended() {
        let mut traces = Traces::default();
        let ended = TraceId::random();
        let running = TraceId::random();
        let now = Instant::now();
        traces.start(ended);
        traces.start(ended);
        traces.end(span(ended, "request"), Vec::new(), true, now, WAIT);
        traces.start(running);

        let flushed = traces.take_ended();

        assert_eq!(names(&flushed), [["request"]]);
        assert_eq!(traces.pending_count(), 2);
    }

    /// Like a background task that starts after its request went out, and that
    /// still runs when the app stops.
    #[test]
    fn a_shutdown_takes_the_ended_spans_of_every_trace() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        traces.start(trace_id);
        traces.start(trace_id);
        traces.end(span(trace_id, "query"), Vec::new(), false, now, WAIT);

        let flushed = traces.take_ended();
        let shut_down = traces.take_all();

        assert_eq!(flushed, Vec::<Vec<Span>>::new());
        assert_eq!(names(&shut_down), [["query"]]);
    }

    /// Flare joins the spans of a trace across requests, so a span whose local
    /// root never ends in this process still goes out.
    #[test]
    fn spans_without_a_local_root_go_out_when_the_last_span_ends() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);

        let ended = traces.end(span(trace_id, "orphan"), Vec::new(), false, now, WAIT);

        assert_eq!(names(&ended), [["orphan"]]);
        assert_eq!(traces.pending_count(), 0);
    }

    #[test]
    fn a_trace_keeps_at_most_the_span_limit_and_always_its_root() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        for _ in 0..=MAX_SPANS_PER_TRACE + 10 {
            traces.start(trace_id);
        }

        for _ in 0..MAX_SPANS_PER_TRACE + 10 {
            traces.end(span(trace_id, "child"), Vec::new(), false, now, WAIT);
        }
        let ready = traces.end(span(trace_id, "root"), Vec::new(), true, now, WAIT);

        let spans = ready.first().map_or(0, Vec::len);
        assert_eq!(spans, MAX_SPANS_PER_TRACE);
        assert!(
            ready
                .first()
                .and_then(|spans| spans.last())
                .is_some_and(|span| span.name == "root")
        );
    }

    #[test]
    fn the_span_limit_counts_the_spans_that_went_out() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        for _ in 0..=MAX_SPANS_PER_TRACE + 10 {
            traces.start(trace_id);
        }
        traces.end(span(trace_id, "root"), Vec::new(), true, now, WAIT);
        let mut sent = traces.take_ended();

        for _ in 0..MAX_SPANS_PER_TRACE + 10 {
            sent.extend(traces.end(span(trace_id, "child"), Vec::new(), false, now, WAIT));
        }

        let spans: usize = sent.iter().map(Vec::len).sum();
        assert_eq!(spans, MAX_SPANS_PER_TRACE);
    }
}

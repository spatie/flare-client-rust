//! Keeps the spans of each trace until the trace is complete.
//!
//! Flare drops a span when its parent is not in the same request. So the spans of
//! a trace must go out together. The OpenTelemetry SDK calls the processor when a
//! span starts and when a span ends, in any order across threads. [`Traces`]
//! counts the open spans of each trace, and gives back a trace when the last open
//! span ends.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use flareapp_core::MAX_SPANS_PER_TRACE;
use flareapp_otlp::{Span, TraceId};

/// The spans of the traces that are not complete yet.
#[derive(Debug, Default)]
pub(crate) struct Traces {
    pending: HashMap<TraceId, PendingTrace>,
    /// When to stop waiting for the open spans of a trace, oldest first. A trace
    /// gets an entry when its local root ends while other spans of the trace are
    /// still open.
    deadlines: VecDeque<(Instant, TraceId)>,
}

/// The spans of one trace that ended, and the number of spans that are still
/// open.
#[derive(Debug, Default)]
struct PendingTrace {
    open: usize,
    spans: Vec<Span>,
    /// `true` when the first span of the trace in this process ended. Without that
    /// span, Flare drops the other spans, because their parent is missing.
    has_local_root: bool,
}

impl Traces {
    /// Counts a span of the trace `trace_id` that started.
    pub(crate) fn start(&mut self, trace_id: TraceId) {
        self.pending.entry(trace_id).or_default().open += 1;
    }

    /// Adds a span that ended, with the `added` spans that the processor made from
    /// the span, and returns the traces that are ready to send.
    ///
    /// A trace is ready when the last open span of the trace ends. A trace is also
    /// ready when its local root ended longer than `wait` ago, also when spans of
    /// the trace are still open. Those spans are lost when they end. The `added`
    /// spans never started in the SDK, so they do not count as open spans.
    ///
    /// The span is dropped when the trace already has [`MAX_SPANS_PER_TRACE`]
    /// spans. A local root is always kept, because the other spans need their
    /// root. The `added` spans go only with their span, as far as the limit
    /// allows.
    pub(crate) fn end(
        &mut self,
        span: Span,
        added: Vec<Span>,
        is_local_root: bool,
        now: Instant,
        wait: Duration,
    ) -> Vec<Vec<Span>> {
        let mut ready = self.expired(now);
        let trace_id = span.trace_id;

        // A span of a trace that went out already. Flare drops the span, because
        // its parent is not in the same request.
        let Some(trace) = self.pending.get_mut(&trace_id) else {
            return ready;
        };

        trace.open = trace.open.saturating_sub(1);
        trace.has_local_root |= is_local_root;
        if is_local_root || trace.spans.len() < MAX_SPANS_PER_TRACE - 1 {
            trace.spans.push(span);
            let room = (MAX_SPANS_PER_TRACE - 1).saturating_sub(trace.spans.len());
            trace.spans.extend(added.into_iter().take(room));
        }

        if trace.open == 0 {
            if let Some(trace) = self
                .pending
                .remove(&trace_id)
                .filter(|trace| trace.has_local_root)
            {
                ready.push(trace.spans);
            }
        } else if is_local_root {
            self.deadlines.push_back((now + wait, trace_id));
        }

        ready
    }

    /// Takes out the traces whose local root ended, also when spans of these
    /// traces are still open. A flush or a shutdown of the provider calls this
    /// function, because the open spans can end too late.
    pub(crate) fn take_ended(&mut self) -> Vec<Vec<Span>> {
        self.deadlines.clear();

        let ended: Vec<TraceId> = self
            .pending
            .iter()
            .filter(|(_, trace)| trace.has_local_root)
            .map(|(trace_id, _)| *trace_id)
            .collect();

        ended
            .iter()
            .filter_map(|trace_id| self.pending.remove(trace_id))
            .map(|trace| trace.spans)
            .collect()
    }

    /// Takes out the traces whose local root ended longer ago than the time limit.
    fn expired(&mut self, now: Instant) -> Vec<Vec<Span>> {
        let mut expired = Vec::new();

        while let Some(&(deadline, trace_id)) = self.deadlines.front() {
            if deadline > now {
                break;
            }
            self.deadlines.pop_front();

            // The trace can be gone already, because its last open span ended.
            if self
                .pending
                .get(&trace_id)
                .is_some_and(|trace| trace.has_local_root)
                && let Some(trace) = self.pending.remove(&trace_id)
            {
                expired.push(trace.spans);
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

    const WAIT: Duration = Duration::from_secs(10);

    fn span(trace_id: TraceId, name: &'static str) -> Span {
        Span::new(trace_id, SpanId::random(), name, SpanKind::Internal)
    }

    fn names(traces: &[Vec<Span>]) -> Vec<Vec<&str>> {
        traces
            .iter()
            .map(|spans| spans.iter().map(|span| span.name.as_ref()).collect())
            .collect()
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
        let other = TraceId::random();
        let now = Instant::now();
        traces.start(waiting);
        traces.start(waiting);
        traces.end(span(waiting, "request"), Vec::new(), true, now, WAIT);
        traces.start(other);

        let later = traces.end(span(other, "other"), Vec::new(), true, now + WAIT, WAIT);

        assert_eq!(names(&later), [vec!["request"], vec!["other"]]);
    }

    #[test]
    fn a_span_that_ends_after_its_trace_went_out_is_dropped() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);
        traces.end(span(trace_id, "request"), Vec::new(), true, now, WAIT);
        traces.take_ended();

        let late = traces.end(span(trace_id, "background"), Vec::new(), false, now, WAIT);

        assert_eq!(late, Vec::<Vec<Span>>::new());
        assert_eq!(traces.pending_count(), 0);
    }

    #[test]
    fn added_spans_go_with_their_span_and_are_not_open_spans() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        let now = Instant::now();
        traces.start(trace_id);
        traces.start(trace_id);

        let added = vec![span(trace_id, "routing"), span(trace_id, "response")];
        let after_root = traces.end(span(trace_id, "request"), added, true, now, WAIT);
        let after_child = traces.end(span(trace_id, "query"), Vec::new(), false, now, WAIT);

        assert_eq!(after_root, Vec::<Vec<Span>>::new());
        assert_eq!(
            names(&after_child),
            [["request", "routing", "response", "query"]]
        );
    }

    #[test]
    fn spans_without_their_local_root_are_dropped() {
        let mut traces = Traces::default();
        let trace_id = TraceId::random();
        traces.start(trace_id);

        let ready = traces.end(
            span(trace_id, "orphan"),
            Vec::new(),
            false,
            Instant::now(),
            WAIT,
        );

        assert_eq!(ready, Vec::<Vec<Span>>::new());
        assert_eq!(traces.pending_count(), 0);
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
        assert_eq!(traces.pending_count(), 1);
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
}

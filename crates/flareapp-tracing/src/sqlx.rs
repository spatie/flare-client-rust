//! Turns the query events of sqlx into `query` spans.
//!
//! sqlx does not create spans. After each query, it sends one `tracing` event with
//! the target `sqlx::query`. sqlx 0.7, 0.8 and 0.9 give that event these fields:
//!
//! - `summary`: the first four words of the SQL, with ` …` when the SQL is longer.
//! - `db.statement`: the whole SQL, but only when it is longer than the summary.
//!   Otherwise it is empty.
//! - `rows_returned` and `rows_affected`.
//! - `elapsed_secs`: how long the query took, in seconds.
//!
//! sqlx sends the event when the query is done, so the span is made afterwards:
//! it ends now, and starts `elapsed_secs` earlier.

use std::fmt;
use std::time::Duration;

use tracing::Event;
use tracing::field::{Field, Visit};

use flareapp_otlp::{KeyValue, Span, SpanId, SpanKind, TraceId, now_unix_nanos};

/// The target of the event that sqlx sends after each query.
pub(crate) const QUERY_TARGET: &str = "sqlx::query";

/// One finished sqlx query, read from its event.
#[derive(Debug, Default)]
pub(crate) struct Query {
    summary: Option<String>,
    statement: Option<String>,
    rows_returned: Option<u64>,
    elapsed_secs: Option<f64>,
}

impl Query {
    /// Reads the query from a sqlx event. Returns `None` when the event does not
    /// have the SQL, for example because a new sqlx version renamed the fields.
    pub(crate) fn read(event: &Event<'_>) -> Option<Self> {
        let mut query = Self::default();
        event.record(&mut query);

        query.summary.is_some().then_some(query)
    }

    /// Returns the SQL of the query. sqlx sends the whole SQL in `db.statement`,
    /// with empty lines around it, or only the `summary` when that is the whole
    /// SQL.
    pub(crate) fn text(&self) -> &str {
        self.statement
            .as_deref()
            .map(str::trim)
            .filter(|statement| !statement.is_empty())
            .or(self.summary.as_deref())
            .unwrap_or_default()
    }

    /// Returns the query as a finished OTLP span in the trace `trace_id`, as a
    /// child of the span `parent_span_id`. The span gets a new span id.
    pub(crate) fn into_span(self, trace_id: TraceId, parent_span_id: SpanId) -> Span {
        let text = self.text().to_owned();

        let end = now_unix_nanos();
        let elapsed = self
            .elapsed_secs
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .unwrap_or_default();
        let start = end.saturating_sub(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));

        // Flare's PHP client also names query spans after their SQL. sqlx binds
        // values as parameters, so the SQL has no values in it.
        let mut span = Span {
            parent_span_id: Some(parent_span_id),
            start_time_unix_nano: start,
            end_time_unix_nano: end,
            ..Span::new(trace_id, SpanId::random(), text.clone(), SpanKind::Client)
        };
        span.attributes.push(KeyValue::new("db.query.text", text));
        if let Some(rows) = self.rows_returned {
            span.attributes
                .push(KeyValue::new("db.response.returned_rows", rows));
        }

        span
    }
}

impl Visit for Query {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "summary" => self.summary = Some(value.to_owned()),
            "db.statement" => self.statement = Some(value.to_owned()),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "rows_returned" {
            self.rows_returned = Some(value);
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.elapsed_secs = Some(value);
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn fmt::Debug) {}
}

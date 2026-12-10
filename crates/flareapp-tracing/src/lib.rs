//! Sends `tracing` data to Flare: spans as traces, events as OTLP logs and as
//! breadcrumbs on error reports, and optionally `error!` events as error reports.
//!
//! ```no_run
//! use tracing_subscriber::prelude::*;
//!
//! tracing_subscriber::registry()
//!     .with(flareapp_tracing::layer().send_logs(tracing::Level::INFO))
//!     .init();
//! ```
//!
//! What the layer does by default:
//!
//! - **Breadcrumbs**: events at INFO or above are kept in the current scope, and the
//!   next error report shows them on its timeline.
//! - **Traces**: spans at INFO or above are sent as traces once you set
//!   `Config::traces_sample_rate`. All spans of a trace go out together when its
//!   root span closes, so keep one root span per unit of work: a request, a job,
//!   a command. A child span that lives longer than the root span, like a spawned
//!   task, delays the whole trace until the child span closes.
//!   [`FlareLayer::spans`] changes the level.
//! - **Span events**: events at INFO or above inside a sent span are added to that
//!   span as `log` events. Errors reported inside a span become `exception`
//!   events.
//! - **Trace links**: an error report made inside a traced span gets the trace
//!   and the span, so Flare links the error to its trace. Flare only shows that
//!   link when the trace is sampled.
//! - **sqlx queries**: each query that sqlx logs becomes a `query` span, a child of
//!   the span the query runs in. See [sqlx queries](#sqlx-queries).
//!
//! Sending logs uses your Flare log quota, so you turn it on with
//! [`FlareLayer::send_logs`]. Error reports from `error!` events use your error
//! quota, so you turn them on with [`FlareLayer::report_errors`].
//!
//! Applications that use `tracing` also get the log lines of dependencies that use
//! the `log` crate: `.init()` of `tracing-subscriber` turns them into `tracing`
//! events, when its default `tracing-log` feature is on.
//!
//! The layer needs a subscriber built on `tracing_subscriber::registry()`, which is
//! what `tracing_subscriber::fmt()` uses too.
//!
//! # Error reports
//!
//! With [`FlareLayer::report_errors`], every `error!` event becomes an error
//! report. Pass the error itself in the `error` field, as a `&dyn Error`:
//!
//! ```
//! # let error = std::io::Error::other("disk full");
//! tracing::error!(error = &error as &dyn std::error::Error, "request failed");
//! ```
//!
//! The report then describes that error:
//!
//! - **Exception class**: the first name in the `Debug` output of the error, like
//!   `RowNotFound` or `reqwest::Error`. The layer reads the `Debug` output,
//!   because a `&dyn Error` does not know its type name. A `std::io::Error` is
//!   different: its report gets the real type name.
//! - **Message**: the `Display` output of the error.
//! - **Previous errors**: the causes of the error, from `Error::source`, the
//!   direct cause first. Each cause gets its class by the same rule as the error,
//!   and its `Display` output as the message.
//! - **Context**: the message and the fields of the event under `log`.
//!
//! Flare groups errors by their class and the first frame of your code. A shared
//! error handler logs every error on the same line, so the class is what keeps
//! different errors apart.
//!
//! An `error!` event without an `error` field becomes a report like
//! `flareapp::report_message`. The class of that report is `Log`, and Flare groups
//! the report by its message. The same happens when the `error` field holds only
//! text, like `error = %error`. When the event has no message, like the events of
//! `#[instrument(err)]`, the report uses the text of the `error` field as the
//! message.
//!
//! # sqlx queries
//!
//! sqlx does not create spans, but it logs every query as a DEBUG event with the
//! target `sqlx::query`. The layer turns these events into `query` spans, with the
//! SQL as the name and as `db.query.text`. This needs no setup, but the events
//! must reach the layer:
//!
//! - A filter on the whole subscriber, like `.with(EnvFilter::new("info"))`, drops
//!   DEBUG events before the layer sees them. Allow the queries, like
//!   `info,sqlx::query=debug`, or put the filter on your log output only:
//!   `fmt::layer().with_filter(EnvFilter::new("info"))`.
//! - `log_statements(LevelFilter::Off)` on the sqlx connect options turns the
//!   events off.
//!
//! Queries only become spans inside a sent trace. The events of sqlx do not say
//! which database a query runs on or whether it failed, so these spans have no
//! `db.system.name` and no error status. The pool of `flareapp-sqlx` adds both.
//! When you use that pool, the layer does not create a second span from the sqlx
//! event.
//!
//! # Entry points
//!
//! Flare files every error, log and trace under the work that started it: a web
//! request, a job or a command. The layer reads this from your spans, with the
//! OpenTelemetry conventions:
//!
//! - A span with `otel.kind = "server"` is a web request, listed under its
//!   `http.request.method` and `http.route`, like `GET /users/{id}`. The Flare
//!   tower and actix integrations create this span for you.
//! - A span with `otel.kind = "consumer"` is a job, listed under the name of the
//!   span. `messaging.destination.name` is the queue it came from.
//! - A span with `flare.span_type = "command"` is a command, listed under the name
//!   of the span, like a subcommand. Its trace is a command too.
//! - A `server` span without `url.full` and `url.path`, like a gRPC span, is not a
//!   web request. The entry point then comes from an outer span, the app-wide
//!   scope or the process.
//! - Outside these spans, the work is the command that started the process,
//!   listed under the name of the executable.
//!
//! The closest of these spans wins, so a job inside a command is still a job.
//!
//! ```
//! #[tracing::instrument(fields(flare.span_type = "command"))]
//! fn import() {
//!     // Logs and errors in here belong to the command `import`.
//! }
//!
//! #[tracing::instrument(
//!     parent = None,
//!     skip_all,
//!     fields(otel.kind = "consumer", messaging.destination.name = "orders"),
//! )]
//! async fn handle_order_message(order_id: u64) {
//!     // Logs and errors in here belong to the job `handle_order_message`.
//! }
//! ```
//!
//! An entry point set on a nested scope with `with_scope` wins over the spans.
//! The spans win over an entry point set on the app-wide scope with
//! `configure_scope`. The docs of [`EntryPoint`](flareapp_core::EntryPoint) list
//! the whole order.

mod entry_spans;
mod exceptions;
mod fields;
mod propagation;
mod spans;
mod sqlx;

use std::borrow::Cow;

use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use flareapp_core::{LogLine, SpanSource, Targets, TraceContext};
use flareapp_otlp::{AnyValue, KeyValue, SpanId};

use crate::entry_spans::read_entry_fields;
use crate::exceptions::capture_reports;
use crate::fields::{Fields, severity};
pub use crate::propagation::{SpanExt, current_traceparent};
#[doc(hidden)]
pub use crate::propagation::{add_entry_fields, expect_sqlx_event, set_entry_fields};
use crate::spans::{SpanData, closest_span_with_data, trace_context};
use crate::sqlx::Query;

/// Creates the Flare layer. Add it to your `tracing_subscriber` registry.
///
/// This function also registers the layer as the owner of the spans. An error
/// report that the app sends inside a traced span then becomes an `exception`
/// event on that span, and the report gets the trace and the span, so Flare
/// links the error to its trace.
///
/// When the app also sends spans through the OpenTelemetry bridge of Flare, the
/// layer makes no spans of its own, because two span pipelines send each trace
/// twice.
/// Logs, breadcrumbs and error reports still go through the layer, and log lines
/// get their trace from the current OpenTelemetry span.
pub fn layer() -> FlareLayer {
    flareapp_core::set_layer_span_source(SpanSource {
        current: propagation::current_trace_context,
        record_report: exceptions::record_report,
    });

    FlareLayer {
        send_logs: None,
        breadcrumbs: Some(Level::INFO),
        span_events: Some(Level::INFO),
        spans: Level::INFO,
        report_errors: false,
    }
}

/// A `tracing_subscriber` layer that sends spans and events to Flare. Create it
/// with [`layer`].
#[derive(Debug, Clone)]
#[must_use]
pub struct FlareLayer {
    send_logs: Option<Level>,
    breadcrumbs: Option<Level>,
    span_events: Option<Level>,
    spans: Level,
    report_errors: bool,
}

impl FlareLayer {
    /// Sends events at `level` or more serious to Flare as OTLP logs. Off by
    /// default, because logs use your Flare log quota.
    pub fn send_logs(mut self, level: Level) -> Self {
        self.send_logs = Some(level);

        self
    }

    /// Keeps events at `level` or more serious as breadcrumbs for error reports.
    /// The default is INFO. `None` turns breadcrumbs off.
    pub fn breadcrumbs(mut self, level: Option<Level>) -> Self {
        self.breadcrumbs = level;

        self
    }

    /// Adds events at `level` or more serious to the span they happen in, as
    /// `log` span events. The default is INFO. `None` turns them off.
    pub fn span_events(mut self, level: Option<Level>) -> Self {
        self.span_events = level;

        self
    }

    /// Sends spans at `level` or more serious as part of a trace. The default is
    /// INFO, so the DEBUG spans of dependencies, like the `request` span of
    /// `tower-http`, stay out of Flare.
    ///
    /// A span below this level is left out, but its children are not. Child
    /// spans, events, reports and sqlx queries inside the left-out span go to its
    /// closest parent span that is sent. When no parent span is sent, a child span
    /// starts a new trace.
    pub fn spans(mut self, level: Level) -> Self {
        self.spans = level;

        self
    }

    /// Also sends `error!` events as error reports. Off by default, because reports
    /// use your Flare error quota. See [error reports](crate#error-reports).
    pub fn report_errors(mut self, report_errors: bool) -> Self {
        self.report_errors = report_errors;

        self
    }

    /// Returns `true` when a span with this metadata is at or above the
    /// [`FlareLayer::spans`] level, so it is part of a trace.
    fn is_traced(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= self.spans
    }

    /// Returns `span`, or its closest parent span that is part of a trace. The
    /// returned span can lack data when tracing was off as the span started. So
    /// this function differs from [`closest_span_with_data`].
    fn closest_traced<'a, S>(&self, span: &SpanRef<'a, S>) -> Option<SpanRef<'a, S>>
    where
        S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    {
        span.scope()
            .find(|ancestor| self.is_traced(ancestor.metadata()))
    }

    /// Returns where an event at `level` goes in Flare.
    fn targets(&self, level: Level) -> Targets {
        Targets {
            log: at_least(level, self.send_logs),
            report: self.report_errors && level == Level::ERROR,
            breadcrumb: at_least(level, self.breadcrumbs),
        }
    }
}

impl<S> Layer<S> for FlareLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        // Store the entry point before the level check below. Logs and reports
        // inside a span that is not traced still need the entry point.
        if let Some(fields) = read_entry_fields(attributes)
            && let Some(span) = context.span(id)
        {
            entry_spans::store(&span, fields);
        }

        // Another integration owns the spans, like the OpenTelemetry bridge. Spans
        // of this layer then send each trace a second time.
        if flareapp_core::span_source().is_some() || !self.is_traced(attributes.metadata()) {
            return;
        }

        let Some(client) = flareapp_core::active_client() else {
            return;
        };

        let sample_rate = client.traces_sample_rate();
        if sample_rate <= 0.0 {
            return;
        }

        let Some(span) = context.span(id) else {
            return;
        };

        // The level decides here, not the data. A traced ancestor without data
        // keeps its children out of traces, as the code below shows.
        let traced_ancestor = span
            .scope()
            .skip(1)
            .find(|ancestor| self.is_traced(ancestor.metadata()));

        // Recording the fields runs app code, like a `Display` impl that logs or
        // panics. That code can lock spans too, so the layer must not hold a span
        // lock while `root` or `child` records the fields.
        let data = match traced_ancestor {
            None => SpanData::root(attributes, sample_rate),
            Some(ancestor) => {
                // A traced ancestor without data started while tracing was off.
                // Its children stay out of traces too, and start no new trace.
                let Some(parent) = ancestor
                    .extensions()
                    .get::<SpanData>()
                    .map(SpanData::as_parent)
                else {
                    return;
                };
                SpanData::child(&parent, attributes)
            }
        };

        // `insert` panics when the span already has data, and the span has data
        // when the app adds this layer twice.
        span.extensions_mut().replace(data);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        let Some(span) = context.span(id) else {
            return;
        };

        entry_spans::record(&span, values);

        if !span
            .extensions()
            .get::<SpanData>()
            .is_some_and(SpanData::is_recording)
        {
            return;
        }

        // Read the values before the span is locked, for the same reason as in
        // `on_new_span`.
        let mut fields = Fields::default();
        values.record(&mut fields);

        if let Some(data) = span.extensions_mut().get_mut::<SpanData>() {
            data.record(fields.values);
        }
    }

    fn on_exit(&self, id: &Id, context: Context<'_, S>) {
        let Some(span) = context.span(id) else {
            return;
        };
        let mut extensions = span.extensions_mut();
        let Some(data) = extensions
            .get_mut::<SpanData>()
            .filter(|data| data.sends_trace())
        else {
            return;
        };

        flareapp_core::with_nested_entry_point(|entry_point| {
            data.set_nested_entry_point(entry_point);
        });
    }

    fn on_close(&self, id: Id, context: Context<'_, S>) {
        let Some(span) = context.span(&id) else {
            return;
        };
        let Some(mut data) = span.extensions_mut().remove::<SpanData>() else {
            return;
        };
        if !data.sends_trace() {
            data.finish(None);
            return;
        }

        // The nested scope of the request usually ends before the root span
        // closes. So the entry point that `on_exit` kept comes first.
        let entry_point = data.take_nested_entry_point().unwrap_or_else(|| {
            flareapp_core::resolve_entry_point(|| entry_spans::closest_entry_point(&span))
        });
        data.finish(Some(&entry_point));

        if let Some(client) = flareapp_core::current() {
            client.send_trace(data.trace.take());
        }
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let metadata = event.metadata();
        let level = *metadata.level();
        let targets = self.targets(level);
        let event_span = context.event_span(event);
        let traced_span = event_span
            .as_ref()
            .and_then(|span| self.closest_traced(span));

        // A sqlx query becomes a span of its own, so it is not also a span event.
        let is_query = metadata.target() == sqlx::QUERY_TARGET;
        let query_span_id = if is_query {
            traced_span
                .as_ref()
                .and_then(|span| record_sqlx_query(span, event))
        } else {
            None
        };

        let span_event = !is_query && at_least(level, self.span_events);
        let marks_error = !is_query && level == Level::ERROR;
        let touches_span = traced_span.is_some() && (span_event || marks_error);

        if !targets.any() && !touches_span {
            return;
        }

        let Some(client) = flareapp_core::active_client() else {
            return;
        };

        let mut line = log_line(event, targets.report);
        // Breadcrumbs and span events do not carry an entry point.
        if targets.log || targets.report {
            line.search_entry_point(|| {
                event_span
                    .as_ref()
                    .and_then(entry_spans::closest_entry_point)
            });
        }

        // `update_span` releases the lock of the span before the report below runs
        // code that locks the span again.
        if let Some(span) = &traced_span {
            update_span(span, &mut line, query_span_id, span_event, marks_error);
        }
        if line.trace.is_none()
            && let Some(source) = flareapp_core::span_source()
        {
            line.trace = (source.current)();
        }

        let exceptions = capture_reports(|| line.send(&client, targets));
        if !exceptions.is_empty()
            && let Some(span) = event_span.as_ref().and_then(closest_span_with_data)
            && let Some(data) = span.extensions_mut().get_mut::<SpanData>()
        {
            for exception in &exceptions {
                data.add_exception(exception);
            }
        }
    }
}

/// Returns `true` when an event at `level` is as serious as `minimum`, or more
/// serious. A `None` minimum means that the feature is off.
fn at_least(level: Level, minimum: Option<Level>) -> bool {
    // In `tracing`, a more serious level is a smaller value: ERROR < WARN < INFO.
    minimum.is_some_and(|minimum| level <= minimum)
}

/// Turns the sqlx query of `event` into a `query` span, a child of `span`.
///
/// Returns the id of the query span when `flareapp-sqlx` already made one for
/// this query. In that case, and when `span` is a database span, the layer makes
/// no second span.
fn record_sqlx_query<S>(span: &SpanRef<'_, S>, event: &Event<'_>) -> Option<SpanId>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let query = Query::read(event)?;
    let mut extensions = span.extensions_mut();
    let data = extensions.get_mut::<SpanData>()?;

    let query_span_id = data.take_expected_query(query.text());
    if query_span_id.is_none() && !data.is_database_span() {
        data.add_finished_child(query.into_span(data.trace_id, data.span_id));
    }

    query_span_id
}

/// Links `line` to `span`, the closest traced span of its event. When
/// `query_span_id` is set, the line belongs to that query span instead.
///
/// With `add_log_event`, the line also becomes a `log` event on the span. With
/// `mark_error`, the span is marked as failed.
fn update_span<S>(
    span: &SpanRef<'_, S>,
    line: &mut LogLine,
    query_span_id: Option<SpanId>,
    add_log_event: bool,
    mark_error: bool,
) where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    // `trace_context` can read a parent span, so it runs before `span` is locked.
    let Some(trace) = trace_context(span) else {
        return;
    };
    let mut extensions = span.extensions_mut();
    let Some(data) = extensions.get_mut::<SpanData>() else {
        return;
    };

    line.trace = Some(TraceContext {
        span_id: query_span_id.unwrap_or(trace.span_id),
        ..trace
    });
    if add_log_event {
        data.add_log_event(line);
    }
    if mark_error {
        data.mark_error(&line.message);
    }
}

/// Builds the log line of an event, without its trace context. With `for_report`,
/// the line also gets a copy of the error in the `error` field.
fn log_line(event: &Event<'_>, for_report: bool) -> LogLine {
    let metadata = event.metadata();
    let mut fields = if for_report {
        Fields::with_error()
    } else {
        Fields::default()
    };
    event.record(&mut fields);

    let mut target = Cow::Borrowed(metadata.target());
    let mut file = metadata.file().map(str::to_owned);
    let mut line_number = metadata.line();

    // `tracing-log` passes on events of the `log` crate with the target `log` and
    // no file or line. `tracing-log` puts the real target, file and line in
    // `log.*` fields, so the layer reads them from there.
    if metadata.target() == "log" && metadata.name() == "log event" {
        let log_fields = fields.values.extract_if(.., |field| {
            matches!(
                (field.key.as_ref(), &field.value),
                ("log.target" | "log.file", AnyValue::String(_))
                    | ("log.line", AnyValue::Int(_))
                    | ("log.module_path", _)
            )
        });
        for field in log_fields {
            match (field.key.as_ref(), field.value) {
                ("log.target", AnyValue::String(value)) => target = Cow::Owned(value),
                ("log.file", AnyValue::String(value)) => file = Some(value),
                ("log.line", AnyValue::Int(value)) => line_number = u32::try_from(value).ok(),
                _ => {}
            }
        }
    }

    fields
        .values
        .push(KeyValue::new("tracing.target", &*target));

    // `#[instrument(err)]` logs only the error, without a message.
    let message = match fields.message.take() {
        Some(message) => message,
        None => fields.error_text().unwrap_or_default().to_owned(),
    };
    let mut log_line = LogLine::new(target, message, severity(*metadata.level()));
    log_line.fields = fields.values;
    log_line.error = fields.error;
    log_line.file = file;
    log_line.line = line_number;

    log_line
}

#[cfg(test)]
mod tests;

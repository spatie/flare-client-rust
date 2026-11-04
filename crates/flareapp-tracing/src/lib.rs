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
//! - **Traces**: spans are sent as traces once you set
//!   `Config::traces_sample_rate`. All spans of a trace go out together when its
//!   root span closes, so keep one root span per unit of work: a request, a job,
//!   a command.
//! - **Span events**: events at INFO or above inside a sent span are added to it as
//!   `rust_log` events. Errors reported inside a span become `rust_exception`
//!   events.
//!
//! Sending logs uses your Flare log quota, so you turn it on with
//! [`FlareLayer::send_logs`].
//!
//! Applications that use `tracing` also get the log lines of dependencies that use
//! the `log` crate: `.init()` of `tracing-subscriber` turns them into `tracing`
//! events, when its default `tracing-log` feature is on.
//!
//! The layer needs a subscriber built on `tracing_subscriber::registry()`, which is
//! what `tracing_subscriber::fmt()` uses too.

mod fields;
mod propagation;
mod spans;

use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use flareapp_core::LogLine;
use flareapp_otlp::KeyValue;

use crate::fields::{Fields, flare_level, severity};
pub use crate::propagation::{SpanExt, current_traceparent};
use crate::spans::SpanData;

/// Creates the Flare layer. Add it to your `tracing_subscriber` registry.
pub fn layer() -> FlareLayer {
    flareapp_core::set_report_listener(propagation::record_report);

    FlareLayer {
        send_logs: None,
        breadcrumbs: Some(Level::INFO),
        span_events: Some(Level::INFO),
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
    /// `rust_log` span events. The default is INFO. `None` turns them off.
    pub fn span_events(mut self, level: Option<Level>) -> Self {
        self.span_events = level;
        self
    }

    /// Also sends `error!` events as error reports, like
    /// `flareapp::report_message`. Off by default, because reports use your Flare
    /// error quota.
    pub fn report_errors(mut self, report_errors: bool) -> Self {
        self.report_errors = report_errors;
        self
    }
}

impl<S> Layer<S> for FlareLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        if flareapp_core::is_worker_thread() {
            return;
        }

        let sample_rate =
            flareapp_core::current().map_or(0.0, |client| client.traces_sample_rate());
        if sample_rate <= 0.0 {
            return;
        }

        let Some(span) = context.span(id) else {
            return;
        };

        let data = match span.parent() {
            Some(parent) => match parent.extensions().get::<SpanData>() {
                Some(parent) => SpanData::child(parent, attributes),
                None => return,
            },
            None => SpanData::root(attributes, sample_rate),
        };

        span.extensions_mut().insert(data);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        if let Some(span) = context.span(id)
            && let Some(data) = span.extensions_mut().get_mut::<SpanData>()
        {
            data.record(values);
        }
    }

    fn on_close(&self, id: Id, context: Context<'_, S>) {
        let Some(span) = context.span(&id) else {
            return;
        };
        let Some(mut data) = span.extensions_mut().remove::<SpanData>() else {
            return;
        };

        if let Some(finished) = data.finish() {
            data.keep(finished);
        }

        if data.is_local_root
            && data.sampled
            && let Some(client) = flareapp_core::current()
        {
            client.send_trace(data.trace.take());
        }
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        // The worker thread's HTTP client logs too. Capturing that would loop.
        if flareapp_core::is_worker_thread() {
            return;
        }

        let metadata = event.metadata();
        let level = *metadata.level();
        // In `tracing`, a more serious level is a smaller value: ERROR < WARN < INFO.
        let at_least = |minimum: Option<Level>| minimum.is_some_and(|minimum| level <= minimum);
        let send_log = at_least(self.send_logs);
        let breadcrumb = at_least(self.breadcrumbs);
        let span_event = at_least(self.span_events);
        let report = self.report_errors && level == Level::ERROR;
        let span = context.event_span(event);
        let touches_span = span.is_some() && (span_event || level == Level::ERROR);

        if !(send_log || breadcrumb || report || touches_span) {
            return;
        }

        let Some(client) = flareapp_core::current() else {
            return;
        };

        let mut fields = Fields::default();
        event.record(&mut fields);
        fields.values.push(KeyValue::new(
            "tracing.target",
            metadata.target().to_owned(),
        ));

        let line = LogLine {
            message: fields.message.unwrap_or_default(),
            level: flare_level(level),
            severity: severity(level),
            fields: fields.values,
            file: metadata.file().map(str::to_owned),
            line: metadata.line(),
        };

        // The span's lock is released at the end of this block, before the report
        // below runs code that locks the span again.
        let mut trace_context = None;
        if let Some(span) = span
            && let Some(data) = span.extensions_mut().get_mut::<SpanData>()
        {
            trace_context = Some((data.trace_id, data.span_id, data.sampled));
            if span_event {
                data.add_log_event(&line);
            }
            if level == Level::ERROR {
                data.mark_error(&line.message);
            }
        }

        if send_log {
            let mut record = line.to_log_record();
            if let Some((trace_id, span_id, sampled)) = trace_context {
                record.trace_id = Some(trace_id);
                record.span_id = Some(span_id);
                record.flags = u32::from(sampled);
            }
            client.send_log(record);
        }
        // Report first, so the report's timeline shows what happened before.
        if report {
            client.send_report(line.to_report());
        }
        if breadcrumb {
            line.record_breadcrumb();
        }
    }
}

#[cfg(test)]
mod tests;

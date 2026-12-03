//! Sends the spans of the OpenTelemetry SDK to Flare.
//!
//! Use this crate when an app or a framework makes its spans with the
//! OpenTelemetry SDK, for example through `tracing-opentelemetry`. Laravel for
//! Rust is such a framework. [`FlareSpanProcessor`] gets each span that ends, and
//! sends the spans to Flare. The processor keeps the spans of one trace together,
//! so a trace usually takes one request to Flare.
//!
//! # Setup
//!
//! Start the Flare client before you build the tracer provider.
//! [`tracer_provider`] builds a provider that samples with the
//! `traces_sample_rate` of the Flare client:
//!
//! ```
//! let provider = flareapp_opentelemetry::tracer_provider();
//! ```
//!
//! An app that builds its own provider adds the processor to that provider. The
//! sampler of that provider then decides which traces Flare gets, because the
//! processor only sends sampled spans:
//!
//! ```
//! use opentelemetry_sdk::trace::SdkTracerProvider;
//!
//! let provider = SdkTracerProvider::builder()
//!     .with_span_processor(flareapp_opentelemetry::FlareSpanProcessor::new())
//!     .with_sampler(flareapp_opentelemetry::sampler())
//!     .build();
//! ```
//!
//! # Keeping a trace together
//!
//! Flare joins the spans of one trace across requests. Still, the processor keeps
//! the spans of a trace together when the processor can, so a trace usually takes
//! one request. The processor keeps the spans of a trace until every span that
//! started in the trace has ended. A child span can end after the first span of
//! the trace in this process, for example the span of a background task that a
//! request started. When a span of the trace is still open
//! [`FlareSpanProcessor::wait_for_open_spans`] after the first span ended, the
//! processor sends the spans that ended. A span that ends after that goes out in
//! a later request.
//!
//! The processor checks the time limit when another span ends, and when the
//! provider flushes or shuts down. A shutdown also sends the ended spans of a
//! trace that still runs, because no span ends after the shutdown. Flushing or
//! shutting down the provider also flushes the Flare client, so the waiting logs
//! and error reports go out too.
//!
//! # Logs and error reports
//!
//! A tracer provider that gets a [`FlareSpanProcessor`] makes the OpenTelemetry
//! spans the spans of Flare. Log lines of the `tracing` integration of Flare then get their trace
//! from the current OpenTelemetry span, and an error report becomes an
//! `exception` event on that span. The `tracing` integration makes no spans of
//! its own, because two span pipelines send each trace twice.
//!
//! An error report also gets the trace and the span of the current
//! OpenTelemetry span, so Flare links the error to its trace. Flare only shows
//! that link for a sampled span.
//!
//! # Flare attributes
//!
//! Each span gets a Flare span type, like `request` or `query`, and the first span
//! of a trace in this process gets the entry point of the trace. The rules are the
//! same as in the `tracing` integration of Flare. Span events stay as they are:
//! Flare reads the log and exception events of `tracing-opentelemetry` itself.
//!
//! The spans of a scope that [`FlareSpanProcessor::scopes_mapped_by_flare`] names
//! get no Flare attributes, because Flare maps the spans of that scope itself.
//!
//! # Instrumentation scopes
//!
//! Each span goes to Flare under its instrumentation scope: the name and the
//! version of the library that recorded the span, like `laravel`. Flare
//! recognizes the spans of a framework by the name of the scope, and does the
//! mapping that is specific to that framework. Name such a scope with
//! [`FlareSpanProcessor::scopes_mapped_by_flare`]. A trace with spans of more than
//! one scope still stays together: the request has one `scopeSpans` entry for
//! each scope. A scope without a version goes out with an empty version.

mod context;
mod convert;
mod traces;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use opentelemetry::Context;
use opentelemetry::trace::Span as _;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::trace::{
    Sampler, SdkTracerProvider, Span as SdkSpan, SpanData, SpanProcessor,
};

use flareapp_otlp::{Span, TraceId};

use crate::traces::Traces;

/// How long the processor waits for the open spans of a trace after the first
/// span of the trace in this process ended. See
/// [`FlareSpanProcessor::wait_for_open_spans`].
const DEFAULT_WAIT_FOR_OPEN_SPANS: Duration = Duration::from_secs(2);

/// How long a flush of the provider waits for the Flare client, the same as the
/// default timeout of `flareapp::flush`.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Builds a tracer provider that sends its spans to Flare.
///
/// The provider has a [`FlareSpanProcessor`], and the sampler of [`sampler`].
/// Start the Flare client first, because the sampler reads the sample rate when
/// this function runs.
pub fn tracer_provider() -> SdkTracerProvider {
    SdkTracerProvider::builder()
        .with_span_processor(FlareSpanProcessor::new())
        .with_sampler(sampler())
        .build()
}

/// Returns the sampler of the Flare client.
///
/// A trace that starts in this process is sampled with the `traces_sample_rate`
/// of the Flare client. A trace that continues a trace of another service follows
/// the decision of that service, as the W3C trace context asks. Without a Flare
/// client, nothing is sampled.
///
/// Start the Flare client first, because this function reads the sample rate
/// when the function runs.
pub fn sampler() -> Sampler {
    let rate = flareapp_core::current().map_or(0.0, |client| client.traces_sample_rate());

    Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(rate)))
}

/// A span processor that sends the spans of the OpenTelemetry SDK to Flare.
///
/// Add the processor to a tracer provider, or build a provider with
/// [`tracer_provider`]. The processor only sends sampled spans, and keeps the
/// spans of one trace together when the processor can. See
/// [keeping a trace together](crate#keeping-a-trace-together).
///
/// The processor never blocks the app: the spans go to the queue of the Flare
/// client, and the worker thread of the Flare client sends them. Without a Flare
/// client, the processor drops the spans.
#[derive(Debug)]
#[must_use]
pub struct FlareSpanProcessor {
    traces: Mutex<Traces>,
    wait_for_open_spans: Duration,
    enrich_spans: Option<fn(&mut Span) -> Vec<Span>>,
    /// The names of the instrumentation scopes whose spans get no Flare
    /// attributes. See [`FlareSpanProcessor::scopes_mapped_by_flare`].
    scopes_mapped_by_flare: Vec<String>,
}

impl FlareSpanProcessor {
    /// Creates a processor that waits 2 seconds for open spans. See
    /// [`FlareSpanProcessor::wait_for_open_spans`].
    ///
    /// A processor does nothing until a tracer provider gets the processor. From
    /// then on, the OpenTelemetry spans are the spans of Flare. See
    /// [logs and error reports](crate#logs-and-error-reports).
    pub fn new() -> Self {
        Self {
            traces: Mutex::new(Traces::default()),
            wait_for_open_spans: DEFAULT_WAIT_FOR_OPEN_SPANS,
            enrich_spans: None,
            scopes_mapped_by_flare: Vec::new(),
        }
    }

    /// Sets a callback that gets each span that ended, before the Flare rules add
    /// the span type and the entry point.
    ///
    /// The callback can change the span, for example add attributes or remove
    /// them. The callback returns extra spans, which the processor sends with the
    /// span, in the trace of the span. Return an empty list to send no extra
    /// spans.
    ///
    /// Framework integrations use this function to add data that the framework
    /// does not record, like the arguments of a command, and to turn data on a
    /// span into child spans, like the phases of a request. Each extra span gets
    /// the trace and the flags of the span. An extra span without a parent gets
    /// the span as its parent. An extra span without a scope goes out under the
    /// scope of the Flare client. The Flare rules then add the span type, as for
    /// every other span.
    pub fn enrich_spans(mut self, enrich: fn(&mut Span) -> Vec<Span>) -> Self {
        self.enrich_spans = Some(enrich);

        self
    }

    /// Names the instrumentation scopes whose spans Flare maps itself. The
    /// processor adds no Flare attributes to the spans of these scopes.
    ///
    /// Flare recognizes the spans of some frameworks by the name of their scope,
    /// like `laravel`, and gives those spans their span types and entry points
    /// itself. For a span of a scope in this list, the processor does not add
    /// `flare.span_type`, the `flare.entry_point.*` attributes or
    /// `process.command`. Flare then gets the span as the framework recorded the
    /// span. The processor still keeps the attribute limit and the event limit of
    /// Flare. The processor also still removes the status message of a span
    /// without the error status, because OpenTelemetry allows a status message
    /// only with the error status.
    ///
    /// A name must match the name of a scope exactly. The extra spans of
    /// [`FlareSpanProcessor::enrich_spans`] are checked by their own scope. An
    /// extra span without a scope goes out under the scope of the Flare client, so
    /// that span still gets the Flare attributes.
    ///
    /// Error reports and log records do not read the attributes that the
    /// processor adds, so this setting does not change their entry point.
    ///
    /// By default, the list is empty, and every span gets the Flare attributes.
    /// Each call replaces the list of an earlier call.
    ///
    /// # Examples
    ///
    /// ```
    /// use flareapp_opentelemetry::FlareSpanProcessor;
    ///
    /// let processor = FlareSpanProcessor::new().scopes_mapped_by_flare(["laravel"]);
    /// ```
    pub fn scopes_mapped_by_flare<I, S>(mut self, scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.scopes_mapped_by_flare = scopes.into_iter().map(Into::into).collect();

        self
    }

    /// Sets how long the processor waits for the open spans of a trace, after the
    /// first span of the trace in this process ended. The default is 2 seconds.
    ///
    /// After this time, the processor sends the spans of the trace that ended. A
    /// span that ends later still goes out, in a later request. The processor
    /// groups these late spans in the same way: a late span goes out when the last
    /// open span of the trace ends, or once this time passed after the late span
    /// ended. The processor checks the time only when another span ends, and on a
    /// flush, so in a quiet process a late span can wait longer.
    ///
    /// Flare joins the spans of one trace across requests, so this time does not
    /// decide which spans Flare gets. A longer time keeps more of a trace in one
    /// request, like the spans of background tasks, but the trace reaches Flare
    /// later.
    pub fn wait_for_open_spans(mut self, limit: Duration) -> Self {
        self.wait_for_open_spans = limit;

        self
    }

    /// Returns the pending traces.
    ///
    /// A panic in another thread poisons the lock. The traces inside stay valid,
    /// so the processor keeps using them.
    fn traces(&self) -> MutexGuard<'_, Traces> {
        self.traces.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `traces`, and waits until the Flare client sent them, at most
    /// `timeout`.
    fn send_and_wait(traces: Vec<Vec<Span>>, timeout: Duration) -> OTelSdkResult {
        send(traces);

        if flareapp_core::flush(timeout) {
            Ok(())
        } else {
            Err(OTelSdkError::Timeout(timeout))
        }
    }
}

impl Default for FlareSpanProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl SpanProcessor for FlareSpanProcessor {
    fn on_start(&self, span: &mut SdkSpan, _context: &Context) {
        let context = span.span_context();
        if context.is_sampled() {
            let trace_id = TraceId::from_bytes(context.trace_id().to_bytes());
            self.traces().start(trace_id);
        }
    }

    fn on_end(&self, data: SpanData) {
        if !data.span_context.is_sampled() {
            return;
        }

        let is_local_root = convert::is_local_root(&data);
        // Convert before the lock: the conversion reads the Flare scope of this
        // thread, and the lock stays short.
        let (span, extra) = convert::span(data, self.enrich_spans, &self.scopes_mapped_by_flare);
        let ready = self.traces().end(
            span,
            extra,
            is_local_root,
            Instant::now(),
            self.wait_for_open_spans,
        );

        send(ready);
    }

    fn force_flush(&self) -> OTelSdkResult {
        let ended = self.traces().take_ended();

        Self::send_and_wait(ended, FLUSH_TIMEOUT)
    }

    // No span ends after a shutdown, so the ended spans of a trace that still runs
    // go out too.
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let spans = self.traces().take_all();

        Self::send_and_wait(spans, timeout)
    }

    // The tracer provider calls this function once, when the provider is built
    // with the processor. Only then do the OpenTelemetry spans reach Flare.
    fn set_resource(&mut self, _resource: &Resource) {
        context::register();
    }
}

/// Queues the spans of each trace on the Flare client. The Flare client sends the
/// spans of one list in one request. Does nothing without a Flare client.
fn send(traces: Vec<Vec<Span>>) {
    if traces.is_empty() {
        return;
    }
    let Some(client) = flareapp_core::current() else {
        return;
    };

    for spans in traces {
        client.send_trace(spans);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No unit test of this crate builds a tracer provider, so the span source of
    // the process stays empty here.
    #[test]
    fn a_processor_without_a_provider_does_not_own_the_spans() {
        let _processor = FlareSpanProcessor::new();

        assert!(flareapp_core::span_source().is_none());
    }
}

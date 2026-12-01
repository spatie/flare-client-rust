//! Sends the spans of the OpenTelemetry SDK to Flare.
//!
//! Use this crate when an app or a framework makes its spans with the
//! OpenTelemetry SDK, for example through `tracing-opentelemetry`. Laravel for
//! Rust is such a framework. [`FlareSpanProcessor`] gets each span that ends, and
//! sends the spans of one trace to Flare together.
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
//! # Whole traces
//!
//! Flare drops a span when its parent is not in the same request. So the
//! processor keeps the spans of a trace until every span that started in the
//! trace has ended. A child span can end after the first span of the trace in this
//! process, for example the span of a background task that a request started.
//! When a span of the trace is still open [`FlareSpanProcessor::wait_for_open_spans`]
//! after the first span ended, the processor sends the spans that ended. A span
//! that ends after that is lost.
//!
//! The processor checks the time limit when another span ends, and when the
//! provider flushes or shuts down. Flushing or shutting down the provider also
//! flushes the Flare client, so the waiting logs and error reports go out too.
//!
//! # Logs and error reports
//!
//! A tracer provider that gets a [`FlareSpanProcessor`] makes the OpenTelemetry
//! spans the spans of Flare. Log lines of the `tracing` integration of Flare then get their trace
//! from the current OpenTelemetry span, and an error report becomes an
//! `exception` event on that span. The `tracing` integration makes no spans of
//! its own, because two span pipelines send each trace twice.
//!
//! # Flare attributes
//!
//! Each span gets a Flare span type, like `request` or `query`, and the first span
//! of a trace in this process gets the entry point of the trace. The rules are the
//! same as in the `tracing` integration of Flare. Span events stay as they are:
//! Flare reads the log and exception events of `tracing-opentelemetry` itself.
//!
//! # Instrumentation scopes
//!
//! Each span goes to Flare under its instrumentation scope: the name and the
//! version of the library that recorded the span, like `laravel`. Flare
//! recognizes the spans of a framework by the name of the scope, and does the
//! mapping that is specific to that framework. The spans of one trace still go
//! out in one request, with one `scopeSpans` entry for each scope. A scope
//! without a version gets the version of the Flare client, because Flare requires
//! a scope version.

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
const DEFAULT_WAIT_FOR_OPEN_SPANS: Duration = Duration::from_secs(10);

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
/// [`tracer_provider`]. The processor only sends sampled spans, and sends the spans
/// of one trace together. See [whole traces](crate#whole-traces).
///
/// The processor never blocks the app: the spans go to the queue of the Flare
/// client, and the worker thread of the Flare client sends them. Without a Flare
/// client, the processor drops the spans.
#[derive(Debug)]
#[must_use]
pub struct FlareSpanProcessor {
    traces: Mutex<Traces>,
    wait_for_open_spans: Duration,
    map_spans: Option<fn(&mut Span)>,
    add_spans: Option<fn(&mut Span) -> Vec<Span>>,
}

impl FlareSpanProcessor {
    /// Creates a processor that waits 10 seconds for open spans. See
    /// [`FlareSpanProcessor::wait_for_open_spans`].
    ///
    /// A processor does nothing until a tracer provider gets the processor. From
    /// then on, the OpenTelemetry spans are the spans of Flare. See
    /// [logs and error reports](crate#logs-and-error-reports).
    pub fn new() -> Self {
        Self {
            traces: Mutex::new(Traces::default()),
            wait_for_open_spans: DEFAULT_WAIT_FOR_OPEN_SPANS,
            map_spans: None,
            add_spans: None,
        }
    }

    /// Runs `map` on each span that ends, before the Flare rules add the span type
    /// and the entry point.
    ///
    /// Framework integrations use this function to give the spans of their
    /// framework a Flare type, like `command`, or a handler type. The Flare rules
    /// keep an attribute that `map` sets, like `flare.span_type`.
    pub fn map_spans(mut self, map: fn(&mut Span)) -> Self {
        self.map_spans = Some(map);

        self
    }

    /// Runs `add` on each span that ends, after the [`map_spans`] function, and
    /// sends the spans that `add` returns in the trace of that span.
    ///
    /// Framework integrations use this function to turn data on a span into child
    /// spans, like the phases of a request. `add` can remove that data from the
    /// span. Each new span gets the trace and the flags of the span. A new span
    /// without a parent gets the span as its parent. A new span without a scope
    /// goes out under the scope of the Flare client. The Flare rules then add the
    /// span type, as for every other span.
    ///
    /// [`map_spans`]: FlareSpanProcessor::map_spans
    pub fn add_spans(mut self, add: fn(&mut Span) -> Vec<Span>) -> Self {
        self.add_spans = Some(add);

        self
    }

    /// Sets how long the processor waits for the open spans of a trace, after the
    /// first span of the trace in this process ended. The default is 10 seconds.
    ///
    /// After this time, the processor sends the spans of the trace that ended. A
    /// span that ends later is lost. A longer time keeps more late spans, like
    /// the spans of background tasks, but the trace reaches Flare later.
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

    /// Sends the traces whose first span ended, and waits until the Flare client
    /// sent them, at most `timeout`.
    fn flush(&self, timeout: Duration) -> OTelSdkResult {
        let ended = self.traces().take_ended();
        send(ended);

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
        let (span, added) = convert::span(data, self.map_spans, self.add_spans);
        let ready = self.traces().end(
            span,
            added,
            is_local_root,
            Instant::now(),
            self.wait_for_open_spans,
        );

        send(ready);
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.flush(FLUSH_TIMEOUT)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.flush(timeout)
    }

    // The tracer provider calls this function once, when the provider is built
    // with the processor. Only then do the OpenTelemetry spans reach Flare.
    fn set_resource(&mut self, _resource: &Resource) {
        context::register();
    }
}

/// Queues each trace on the Flare client, which sends the spans of a trace in one
/// request. Does nothing without a Flare client.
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

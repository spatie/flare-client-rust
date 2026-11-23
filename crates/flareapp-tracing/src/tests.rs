use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{
    self, FakeTransport, GatedTransport, TRACEPARENT, json_attribute, secs, span_named,
    string_value,
};

use super::*;

mod entry_points;
mod logs;
mod propagation;
mod reports;
mod sqlx_queries;
mod traces;

/// Starts the Flare client with a recording transport and tracing off, and runs
/// `work` with `layer` in a nested scope.
fn run<W: FnOnce()>(layer: FlareLayer, work: W) -> FakeTransport {
    run_sampled(0.0, layer, work)
}

/// Like [`run`], with tracing turned on at `sample_rate`.
fn run_sampled<W: FnOnce()>(sample_rate: f64, layer: FlareLayer, work: W) -> FakeTransport {
    test_support::run_traced(
        layer,
        |config| config.traces_sample_rate(sample_rate),
        || flareapp_core::with_scope(|_| {}, work),
    )
}

/// Returns the names of `spans`, in the same order.
fn span_names(spans: &[Value]) -> Vec<Value> {
    spans.iter().map(|span| span["name"].clone()).collect()
}

/// Runs `work` in the `consumer` span of a job, as the OpenTelemetry messaging
/// conventions describe it.
fn in_job<W: FnOnce()>(work: W) {
    let _job = tracing::info_span!(
        "handle_order_message",
        otel.kind = "consumer",
        messaging.destination.name = "orders",
    )
    .entered();
    work();
}

/// Returns a report of the error `my_app::PaymentFailed`.
fn payment_failed() -> flareapp_core::Report {
    flareapp_core::Report::new(
        "my_app::PaymentFailed",
        "payment failed",
        std::panic::Location::caller(),
    )
}

/// Sends `report` with the global Flare client, like an app that reports an
/// error. Returns the tracking id of the report.
fn send(report: flareapp_core::Report) -> Option<flareapp_core::ReportId> {
    flareapp_core::current().unwrap().send_report(report)
}

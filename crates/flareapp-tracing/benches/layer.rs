//! Measures the work that the Flare layer does on the app thread: for each event,
//! for each span, and for each poll of a traced request.
//!
//! Run the benchmarks with `cargo bench -p flareapp-tracing`. To measure a change,
//! save the numbers before the change with
//! `cargo bench -p flareapp-tracing -- --save-baseline before`. Then make the
//! change and run `cargo bench -p flareapp-tracing -- --baseline before`.
//!
//! The Flare client sends to a transport that drops each request, so no request
//! goes over the network.

use std::future::{self, Future};
use std::pin::pin;
use std::task::{Context, Waker};

use criterion::{Criterion, criterion_group, criterion_main};
use tracing::{Instrument, Level};
use tracing_subscriber::layer::SubscriberExt;

use flareapp_core::test_support::DiscardTransport;
use flareapp_core::{Config, EntryPoint, Guard, Scope, ScopeFutureExt};
use flareapp_tracing::FlareLayer;

/// Starts the Flare client with a transport that drops each request.
fn start_flare(traces_sample_rate: f64) -> Guard {
    flareapp_core::init(
        Config::new()
            .api_key("bench")
            .transport(DiscardTransport)
            .traces_sample_rate(traces_sample_rate),
    )
}

/// Runs `bench` with `layer` on a registry, for the current thread only.
fn with_layer<F: FnOnce()>(layer: FlareLayer, bench: F) {
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, bench);
}

/// An `info!` event outside a span. With the default settings, the event becomes
/// a breadcrumb. With `send_logs`, the event also becomes an OTLP log record.
fn events(criterion: &mut Criterion) {
    let _flare = start_flare(0.0);
    let mut group = criterion.benchmark_group("event");

    with_layer(flareapp_tracing::layer(), || {
        group.bench_function("breadcrumb", |bencher| {
            bencher.iter(|| tracing::info!(order_id = 7, "order placed"));
        });
    });
    with_layer(flareapp_tracing::layer().send_logs(Level::INFO), || {
        group.bench_function("send_logs", |bencher| {
            bencher.iter(|| tracing::info!(order_id = 7, "order placed"));
        });
    });

    group.finish();
}

/// A root span with one child span. At a sample rate of 1, closing the root span
/// sends the trace.
fn spans(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("span");

    for sample_rate in [0.0, 1.0] {
        let _flare = start_flare(sample_rate);
        with_layer(flareapp_tracing::layer(), || {
            group.bench_function(format!("sample_rate_{sample_rate}"), |bencher| {
                bencher.iter(|| {
                    let root = tracing::info_span!("checkout", order_id = 7);
                    let _root = root.enter();
                    tracing::info_span!("load_cart").in_scope(|| {});
                });
            });
        });
    }

    group.finish();
}

/// One poll of a request future, wrapped the way the tower integration wraps it:
/// a Flare scope with a web entry point around a sampled root span. The span exits
/// after each poll, and the layer reads the entry point of the scope then.
fn polls(criterion: &mut Criterion) {
    let _flare = start_flare(1.0);

    with_layer(flareapp_tracing::layer(), || {
        let mut scope = Scope::default();
        scope.set_entry_point(
            EntryPoint::web("https://shop.test/users/7")
                .handler_identifier("GET /users/{id}")
                .handler_type("axum_route"),
        );
        let span = tracing::info_span!(parent: None, "request");
        let mut request = pin!(
            future::pending::<()>()
                .instrument(span)
                .with_flare_scope(scope)
        );
        let mut context = Context::from_waker(Waker::noop());

        criterion.bench_function("poll/request", |bencher| {
            bencher.iter(|| request.as_mut().poll(&mut context));
        });
    });
}

criterion_group!(benches, events, spans, polls);
criterion_main!(benches);

//! Measures the work that the web integrations do on the app thread for each
//! request: they read the request into a [`RequestDetails`], and then turn it into
//! the request span and the scope.
//!
//! Run the benchmarks with `cargo bench -p flareapp-web`. To measure a change,
//! save the numbers before the change with
//! `cargo bench -p flareapp-web -- --save-baseline before`. Then make the change
//! and run `cargo bench -p flareapp-web -- --baseline before`.
//!
//! The Flare client sends to a transport that drops each request, so no request
//! goes over the network.

use criterion::{Criterion, criterion_group, criterion_main};
use tracing_subscriber::layer::SubscriberExt;

use flareapp_core::Config;
use flareapp_core::test_support::DiscardTransport;
use flareapp_web::RequestDetails;

/// The 15 headers of a request from a browser, behind a proxy.
const HEADERS: [(&str, &str); 15] = [
    ("host", "shop.test"),
    (
        "user-agent",
        "Mozilla/5.0 (Macintosh; Mac OS X 14_5) Firefox/128.0",
    ),
    ("accept", "text/html,application/xhtml+xml,*/*;q=0.8"),
    ("accept-encoding", "gzip, deflate, br, zstd"),
    ("accept-language", "en-US,en;q=0.5"),
    ("cache-control", "no-cache"),
    ("connection", "keep-alive"),
    ("cookie", "session=4f2a9c1e7b; theme=dark"),
    ("referer", "https://shop.test/users"),
    ("sec-fetch-dest", "document"),
    ("sec-fetch-mode", "navigate"),
    ("sec-fetch-site", "same-origin"),
    ("upgrade-insecure-requests", "1"),
    ("x-forwarded-for", "203.0.113.7"),
    ("x-request-id", "0d6c3b8e-58c1-4a5e-9f3a-2b7e1c4d9a60"),
];

/// Reads a request into a [`RequestDetails`], and returns its span and its scope.
fn request() -> (tracing::Span, flareapp_core::Scope) {
    let mut details = RequestDetails {
        method: "GET".to_owned(),
        url: "https://shop.test/users/7?tab=orders".to_owned(),
        path: "/users/7".to_owned(),
        query: Some("tab=orders".to_owned()),
        scheme: "https".to_owned(),
        host: Some("shop.test".to_owned()),
        route: Some("/users/{id}".to_owned()),
        framework: Some("axum"),
        ..RequestDetails::default()
    };
    details.read_headers(
        HEADERS
            .iter()
            .map(|&(name, value)| (name, value.as_bytes())),
    );

    details.into_span_and_scope()
}

/// One request with the Flare layer, with traces off and on. Traces are off at the
/// default sample rate of 0, and on at a sample rate of 1. Each iteration drops
/// the span, so with traces on, each iteration also sends a trace.
fn requests(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("request");

    for (name, sample_rate) in [("traces_off", 0.0), ("traces_on", 1.0)] {
        let _flare = flareapp_core::init(
            Config::new()
                .api_key("bench")
                .transport(DiscardTransport)
                .traces_sample_rate(sample_rate),
        );
        let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
        tracing::subscriber::with_default(subscriber, || {
            group.bench_function(name, |bencher| bencher.iter(request));
        });
    }

    group.finish();
}

criterion_group!(benches, requests);
criterion_main!(benches);

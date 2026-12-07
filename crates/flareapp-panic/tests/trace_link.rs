//! Panic reports inside a span of the `tracing` integration link to that span.
//!
//! This test has its own test binary, because the panic hook is global.

use std::thread;
use std::time::Duration;

use tracing_subscriber::layer::SubscriberExt;

use flareapp_core::test_support::{self, span_named};

#[test]
fn panic_reports_link_to_the_span_that_panicked() {
    let transport = test_support::run(
        |config| {
            config
                .traces_sample_rate(1.0)
                .shutdown_timeout(Duration::from_secs(5))
        },
        || {
            flareapp_panic::install();
            let result = thread::spawn(|| {
                let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
                tracing::subscriber::with_default(subscriber, || {
                    let _checkout = tracing::info_span!("checkout").entered();
                    panic!("payment failed");
                });
            })
            .join();
            assert!(result.is_err());
        },
    );

    let report = &transport.bodies("/v1/errors")[0];
    let spans = transport.spans();
    let checkout = span_named(&spans, "checkout");
    assert_eq!(report["traceId"], checkout["traceId"]);
    assert_eq!(report["spanId"], checkout["spanId"]);
    assert_eq!(report["traceSampled"], true);
}

//! Checks which span gets the `exception` event of an `error!` event. The test needs
//! a global subscriber, like in an app. With a global subscriber, code inside the
//! layer sees the current span of the thread, and not the parent of the event.

use serde_json::Value;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, json_attribute, span_named, string_value};

/// Returns the number of `exception` events of the span called `name`.
fn exception_count(spans: &[Value], name: &str) -> usize {
    span_named(spans, name)["events"]
        .as_array()
        .map_or(0, |events| {
            events
                .iter()
                .filter(|event| {
                    json_attribute(event, "flare.span_event_type")
                        == Some(&string_value("exception"))
                })
                .count()
        })
}

#[test]
fn error_events_with_a_parent_put_the_exception_on_that_span() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            tracing_subscriber::registry()
                .with(flareapp_tracing::layer().report_errors(true))
                .init();

            let other = tracing::info_span!("other");
            let _checkout = tracing::info_span!("checkout").entered();
            tracing::error!(parent: &other, "payment failed");
        },
    );
    let spans = transport.spans();

    assert_eq!(
        (
            exception_count(&spans, "other"),
            exception_count(&spans, "checkout"),
        ),
        (1, 0)
    );
}

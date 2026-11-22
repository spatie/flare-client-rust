//! Checks that span fields whose `Display` logs do not hang the app. It needs a
//! global subscriber, like in an app: a scoped one drops the nested log.

use std::fmt;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, json_attribute, span_named, string_value};

/// A value whose `Display` logs, like a type that logs a cache miss.
struct LogsWhenShown;

impl fmt::Display for LogsWhenShown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        tracing::warn!("shown");

        f.write_str("value")
    }
}

#[test]
fn span_fields_that_log_do_not_hang() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            tracing_subscriber::registry()
                .with(flareapp_tracing::layer())
                .init();

            let (done, finished) = mpsc::channel();
            thread::spawn(move || {
                let root = tracing::info_span!("checkout").entered();
                drop(tracing::info_span!("payment", value = %LogsWhenShown).entered());

                let refund = tracing::info_span!("refund", value = tracing::field::Empty).entered();
                refund.record("value", tracing::field::display(LogsWhenShown));
                drop(refund);
                drop(root);

                done.send(()).unwrap();
            });

            finished
                .recv_timeout(Duration::from_secs(10))
                .expect("the spans hang");
        },
    );

    let spans = transport.spans();
    for name in ["payment", "refund"] {
        let span = span_named(&spans, name);
        assert_eq!(
            json_attribute(span, "value"),
            Some(&string_value("value")),
            "{name}"
        );
    }
}

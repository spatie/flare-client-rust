//! Checks events of the `log` crate that `tracing-log` passes on. It sets the
//! global logger, so it is a test binary of its own.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a panic is a clear failure in a test"
)]

use std::sync::LazyLock;

use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, json_attribute, string_value};

/// The `scopeLogs` entry that Flare got for one `warn!` event of the `log` crate,
/// and the line of that event. The event runs once per test binary, because it
/// sets the global logger.
static LOGGED: LazyLock<(Value, u32)> = LazyLock::new(|| {
    let mut line = 0;
    let transport = test_support::run(
        |config| config,
        || {
            // Not `.init()`: with its `tracing-log` feature, it sets the logger too.
            let subscriber = tracing_subscriber::registry()
                .with(flareapp_tracing::layer().send_logs(tracing::Level::INFO));
            tracing::subscriber::set_global_default(subscriber).unwrap();
            tracing_log::LogTracer::init().unwrap();

            line = line!() + 1;
            log::warn!(target: "ureq::unit", "connection refused");
        },
    );
    let scope_logs = transport.bodies("/v1/logs")[0]["resourceLogs"][0]["scopeLogs"][0].clone();

    (scope_logs, line)
});

/// Returns the log record of the `warn!` event.
fn record() -> &'static Value {
    &LOGGED.0["logRecords"][0]
}

#[test]
fn log_events_get_their_target_as_scope() {
    assert_eq!(LOGGED.0["scope"]["name"], "ureq::unit");
}

#[test]
fn log_events_keep_their_target() {
    assert_eq!(
        json_attribute(record(), "tracing.target"),
        Some(&string_value("ureq::unit"))
    );
}

#[test]
fn log_events_keep_their_code_location() {
    assert_eq!(
        (
            json_attribute(record(), "code.file.path"),
            json_attribute(record(), "code.line.number")
        ),
        (
            Some(&string_value(file!())),
            Some(&json!({ "intValue": LOGGED.1 }))
        )
    );
}

#[test]
fn log_events_do_not_send_the_log_fields_of_tracing_log() {
    assert_eq!(
        (
            json_attribute(record(), "log.target"),
            json_attribute(record(), "log.file")
        ),
        (None, None)
    );
}

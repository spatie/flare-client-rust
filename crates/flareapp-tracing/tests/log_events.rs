//! Checks events of the `log` crate that `tracing-log` passes on. It sets the
//! global logger, so it is a test binary of its own.

use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

use flareapp_core::test_support;

#[test]
fn log_events_keep_their_target_and_location() {
    let transport = test_support::run(
        |config| config,
        || {
            // Not `.init()`: with its `tracing-log` feature, it sets the logger too.
            let subscriber = tracing_subscriber::registry()
                .with(flareapp_tracing::layer().send_logs(tracing::Level::INFO));
            tracing::subscriber::set_global_default(subscriber).unwrap();
            tracing_log::LogTracer::init().unwrap();

            log::warn!(target: "ureq::unit", "connection refused");
        },
    );

    let body = &transport.bodies("/v1/logs")[0];
    let scope_logs = &body["resourceLogs"][0]["scopeLogs"][0];
    let record = &scope_logs["logRecords"][0];
    assert_eq!(scope_logs["scope"]["name"], "ureq::unit");
    assert_eq!(
        attribute(record, "tracing.target"),
        Some(&json!({ "stringValue": "ureq::unit" }))
    );
    assert_eq!(
        attribute(record, "code.file.path"),
        Some(&json!({ "stringValue": file!() }))
    );
    assert!(attribute(record, "code.line.number").is_some());
    assert_eq!(attribute(record, "log.target"), None);
    assert_eq!(attribute(record, "log.file"), None);
}

fn attribute<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    record["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

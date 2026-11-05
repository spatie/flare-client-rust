//! Checks that the stack trace of a report starts at the function that made it.
//!
//! This is an integration test, so its crate is not an internal Flare crate and
//! its frames are kept.

#![cfg(feature = "backtrace")]

use serde_json::Value;

use flareapp::Level;
use flareapp_core::test_support;

/// Runs `report` with Flare started, and returns the stack trace of the report.
fn stack_trace_of<F: FnOnce()>(report: F) -> Value {
    let transport = test_support::run_with(flareapp::config!().api_key("secret"), report);

    let report = transport
        .bodies("/v1/errors")
        .into_iter()
        .next()
        .unwrap_or_default();

    report.get("stacktrace").cloned().unwrap_or_default()
}

fn assert_starts_at(frames: &Value, function: &str) {
    let first = &frames[0];

    assert_eq!(first["method"], function, "{frames:#}");
    assert_eq!(first["isApplicationFrame"], true, "{frames:#}");
    assert!(
        first["file"]
            .as_str()
            .unwrap_or_default()
            .ends_with("stack_trace.rs"),
        "{frames:#}"
    );
    assert!(first["lineNumber"].as_u64().unwrap_or(0) > 0, "{frames:#}");
}

fn report_an_error() {
    flareapp::report_error(&std::io::Error::other("disk full"));
}

fn report_a_message() {
    flareapp::report_message("stock low", Level::Warning);
}

#[test]
fn report_error_starts_at_the_calling_function() {
    assert_starts_at(&stack_trace_of(report_an_error), "report_an_error");
}

#[test]
fn report_message_starts_at_the_calling_function() {
    assert_starts_at(&stack_trace_of(report_a_message), "report_a_message");
}

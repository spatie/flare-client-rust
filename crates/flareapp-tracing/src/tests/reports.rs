//! Error reports: error events that become reports, and their breadcrumbs.

use super::*;

/// Reports an error after a few events, and returns the events of the report.
fn breadcrumb_events() -> Vec<Value> {
    let recorder = run(layer(), || {
        tracing::debug!("not a breadcrumb");
        tracing::info!(order_id = 7, "checkout started");
        tracing::warn!("payment slow");
        send(payment_failed());
    });

    recorder.bodies("/v1/errors")[0]["events"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn error_reports_show_events_from_the_breadcrumb_level_as_breadcrumbs() {
    let events = breadcrumb_events();
    let messages: Vec<&Value> = events
        .iter()
        .map(|event| &event["attributes"]["log.message"])
        .collect();

    assert_eq!(
        messages,
        [&json!("checkout started"), &json!("payment slow")]
    );
}

#[test]
fn breadcrumbs_are_log_events() {
    assert_eq!(breadcrumb_events()[0]["type"], "log");
}

#[test]
fn breadcrumbs_have_the_level_of_the_event() {
    let events = breadcrumb_events();

    assert_eq!(
        (
            &events[0]["attributes"]["log.level"],
            &events[1]["attributes"]["log.level"]
        ),
        (&json!("info"), &json!("warning"))
    );
}

#[test]
fn breadcrumbs_have_the_fields_of_the_event() {
    assert_eq!(
        breadcrumb_events()[0]["attributes"]["log.context"]["order_id"],
        7
    );
}

/// Logs an `error!` event with a layer that reports errors, and returns the
/// reports Flare got.
fn error_event_reports() -> Vec<Value> {
    let recorder = run(layer().report_errors(true), || {
        tracing::error!(order_id = 7, "payment failed");
    });

    recorder.bodies("/v1/errors")
}

#[test]
fn reports_error_events_when_asked() {
    assert_eq!(error_event_reports().len(), 1);
}

#[test]
fn error_event_reports_have_the_class_message_and_level() {
    let reports = error_event_reports();

    assert_eq!(
        (
            &reports[0]["exceptionClass"],
            &reports[0]["message"],
            &reports[0]["level"]
        ),
        (&json!("Log"), &json!("payment failed"), &json!("error"))
    );
}

#[test]
fn error_event_reports_point_to_the_log_location() {
    let reports = error_event_reports();

    let file = reports[0]["stacktrace"][0]["file"].as_str().unwrap();
    assert!(file.ends_with(file!()), "{file}");
}

#[test]
fn error_event_reports_have_the_fields_of_the_event() {
    let reports = error_event_reports();

    assert_eq!(
        reports[0]["attributes"]["context.custom"]["log"]["order_id"],
        7
    );
}

#[derive(Debug)]
struct ConnectionRefused;

impl std::fmt::Display for ConnectionRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("connection refused")
    }
}

impl std::error::Error for ConnectionRefused {}

#[derive(Debug)]
struct UpstreamFailed(ConnectionRefused);

impl std::fmt::Display for UpstreamFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("upstream call failed")
    }
}

impl std::error::Error for UpstreamFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Logs an `error!` event with an `error` field, like a shared error handler of
/// a web app, and returns the report Flare got.
fn error_field_report() -> Value {
    let recorder = run(layer().report_errors(true), || {
        let error = UpstreamFailed(ConnectionRefused);
        tracing::error!(
            error = &error as &dyn std::error::Error,
            order_id = 7,
            "request failed"
        );
    });

    recorder.bodies("/v1/errors").remove(0)
}

#[test]
fn error_events_with_an_error_field_report_the_error() {
    let report = error_field_report();

    assert_eq!(
        (&report["exceptionClass"], &report["message"]),
        (&json!("UpstreamFailed"), &json!("upstream call failed"))
    );
}

#[test]
fn error_events_with_an_error_field_are_not_logs() {
    let report = error_field_report();

    assert_eq!(
        (&report["isLog"], &report["level"]),
        (&Value::Null, &Value::Null)
    );
}

#[test]
fn error_events_with_an_error_field_keep_the_log_message_as_context() {
    let report = error_field_report();

    let log = &report["attributes"]["context.custom"]["log"];
    assert_eq!(
        (&log["message"], &log["order_id"]),
        (&json!("request failed"), &json!(7))
    );
}

#[test]
fn error_events_with_an_error_field_list_the_causes() {
    let report = error_field_report();

    assert_eq!(
        report["attributes"]["context.custom"]["error"]["sources"],
        json!([{ "class": "ConnectionRefused", "message": "connection refused" }])
    );
}

#[test]
fn error_fields_with_text_stay_log_reports() {
    let recorder = run(layer().report_errors(true), || {
        tracing::error!(error = %ConnectionRefused, "request failed");
    });

    let report = &recorder.bodies("/v1/errors")[0];
    assert_eq!(
        (&report["exceptionClass"], &report["message"]),
        (&json!("Log"), &json!("request failed"))
    );
}

#[tracing::instrument(err)]
fn call_upstream() -> Result<(), ConnectionRefused> {
    Err(ConnectionRefused)
}

/// Calls a function with `#[instrument(err)]` that fails. That attribute logs the
/// `Display` text of the error, without a message. Returns what the Flare client
/// sent.
fn instrumented_error() -> FakeTransport {
    run(layer().report_errors(true).send_logs(Level::ERROR), || {
        let _ = call_upstream();
    })
}

#[test]
fn instrumented_errors_use_the_error_as_the_report_message() {
    let report = &instrumented_error().bodies("/v1/errors")[0];

    assert_eq!(report["message"], "connection refused");
}

#[test]
fn instrumented_errors_use_the_error_as_the_log_message() {
    assert_eq!(
        instrumented_error().log_records()[0]["body"],
        string_value("connection refused")
    );
}

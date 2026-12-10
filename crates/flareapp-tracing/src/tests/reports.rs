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
fn error_events_with_an_error_field_send_the_causes_as_previous_errors() {
    let report = error_field_report();

    assert_eq!(
        report["previous"],
        json!([{
            "exceptionClass": "ConnectionRefused",
            "message": "connection refused",
            "stacktrace": [],
        }])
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

/// Sends a report inside a `payment` span, a child of a `checkout` root span.
/// Returns the spans and the report that Flare got.
fn report_in_a_trace() -> (Vec<Value>, Value) {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _payment = tracing::info_span!("payment").entered();
        send(payment_failed());
    });

    (recorder.spans(), recorder.bodies("/v1/errors")[0].clone())
}

/// Returns the trace fields of a report: `traceId`, `spanId` and
/// `traceSampled`.
fn trace_fields(report: &Value) -> (Option<&Value>, Option<&Value>, Option<&Value>) {
    (
        report.get("traceId"),
        report.get("spanId"),
        report.get("traceSampled"),
    )
}

#[test]
fn reports_in_a_span_link_to_that_span() {
    let (spans, report) = report_in_a_trace();
    let payment = span_named(&spans, "payment");

    assert_eq!(
        trace_fields(&report),
        (
            Some(&payment["traceId"]),
            Some(&payment["spanId"]),
            Some(&json!(true))
        )
    );
}

#[test]
fn reports_outside_a_span_have_no_trace() {
    let recorder = run_sampled(1.0, layer(), || {
        send(payment_failed());
    });

    let report = &recorder.bodies("/v1/errors")[0];
    assert_eq!(trace_fields(report), (None, None, None));
}

#[test]
fn reports_have_no_trace_when_tracing_is_off() {
    let recorder = run(layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        send(payment_failed());
    });

    let report = &recorder.bodies("/v1/errors")[0];
    assert_eq!(trace_fields(report), (None, None, None));
}

#[test]
fn reports_in_a_trace_that_is_not_sampled_link_to_the_trace_without_sampling() {
    let unsampled = TRACEPARENT.replace("-01", "-00");
    let recorder = run_sampled(1.0, layer(), || {
        let root = tracing::info_span!("request");
        assert!(root.set_parent_from_traceparent(&unsampled));
        let _root = root.entered();
        send(payment_failed());
    });

    let report = &recorder.bodies("/v1/errors")[0];
    assert_eq!(recorder.spans(), Vec::<Value>::new());
    assert_eq!(report["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
    assert_eq!(report["traceSampled"], false);
}

#[test]
fn reports_in_a_continued_trace_link_to_the_span_of_this_process() {
    let recorder = run_sampled(0.0001, layer(), || {
        let root = tracing::info_span!("request");
        assert!(root.set_parent_from_traceparent(TRACEPARENT));
        let _root = root.entered();
        send(payment_failed());
    });

    let report = &recorder.bodies("/v1/errors")[0];
    let request = span_named(&recorder.spans(), "request").clone();
    assert_eq!(
        trace_fields(report),
        (
            Some(&json!("5b8efaf69a4d3c2b1e0f6a7b8c9daebf")),
            Some(&request["spanId"]),
            Some(&json!(true))
        )
    );
}

#[test]
fn reports_in_a_span_past_the_span_limit_link_to_the_closest_sent_span() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("import").entered();
        for _ in 0..1100 {
            let _row = tracing::info_span!("row").entered();
        }
        let _late = tracing::info_span!("late row").entered();
        send(payment_failed());
    });

    let report = &recorder.bodies("/v1/errors")[0];
    let import = span_named(&recorder.spans(), "import").clone();
    assert_eq!(
        trace_fields(report),
        (
            Some(&import["traceId"]),
            Some(&import["spanId"]),
            Some(&json!(true))
        )
    );
}

#[test]
fn error_events_link_their_report_to_the_span_of_the_event() {
    let recorder = run_sampled(1.0, layer().report_errors(true), || {
        let _root = tracing::info_span!("checkout").entered();
        let _payment = tracing::info_span!("payment").entered();
        tracing::error!("payment failed");
    });

    let report = &recorder.bodies("/v1/errors")[0];
    let payment = span_named(&recorder.spans(), "payment").clone();
    assert_eq!(
        trace_fields(report),
        (
            Some(&payment["traceId"]),
            Some(&payment["spanId"]),
            Some(&json!(true))
        )
    );
}

#[test]
fn error_events_without_a_parent_have_no_trace() {
    let recorder = run_sampled(1.0, layer().report_errors(true), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::error!(parent: None, "payment failed");
    });

    let report = &recorder.bodies("/v1/errors")[0];
    assert_eq!(trace_fields(report), (None, None, None));
}

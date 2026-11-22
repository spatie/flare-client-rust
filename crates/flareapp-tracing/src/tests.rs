use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, FakeTransport, json_attribute, span_named, string_value};

use super::*;

/// Starts the Flare client with a recording transport and tracing off, and runs
/// `work` with `layer` in a nested scope.
fn run<W: FnOnce()>(layer: FlareLayer, work: W) -> FakeTransport {
    run_sampled(0.0, layer, work)
}

/// Like [`run`], with tracing turned on at `sample_rate`.
fn run_sampled<W: FnOnce()>(sample_rate: f64, layer: FlareLayer, work: W) -> FakeTransport {
    test_support::run_traced(
        layer,
        |config| config.traces_sample_rate(sample_rate),
        || flareapp_core::with_scope(|_| {}, work),
    )
}

/// Returns the `scopeLogs` entries of all log requests.
fn scope_logs(recorder: &FakeTransport) -> Vec<Value> {
    recorder
        .bodies("/v1/logs")
        .iter()
        .flat_map(|body| {
            body["resourceLogs"][0]["scopeLogs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn sends_no_logs_by_default() {
    let recorder = run(layer(), || tracing::info!("order placed"));

    assert_eq!(recorder.log_records(), Vec::<Value>::new());
}

#[test]
fn sends_logs_from_the_chosen_level() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::debug!("too detailed");
        tracing::warn!("slow checkout");
    });

    let bodies: Vec<Value> = recorder
        .log_records()
        .iter()
        .map(|record| record["body"].clone())
        .collect();
    assert_eq!(bodies, [string_value("slow checkout")]);
}

#[test]
fn logs_get_the_otlp_severity() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("order placed");
    });

    let records = recorder.log_records();
    assert_eq!(
        (&records[0]["severityNumber"], &records[0]["severityText"]),
        (&json!(9), &json!("INFO"))
    );
}

#[test]
fn log_fields_keep_their_types() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!(order_id = 7, paid = true, total = 9.5, "order placed");
    });

    let records = recorder.log_records();
    let fields: Vec<Option<&Value>> = ["order_id", "paid", "total"]
        .iter()
        .map(|key| json_attribute(&records[0], key))
        .collect();
    assert_eq!(
        fields,
        [
            Some(&json!({ "intValue": 7 })),
            Some(&json!({ "boolValue": true })),
            Some(&json!({ "doubleValue": 9.5 })),
        ]
    );
}

#[test]
fn debug_fields_are_sent_as_text() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!(user = ?Some("ada"), "slow checkout");
    });

    let records = recorder.log_records();
    assert_eq!(
        json_attribute(&records[0], "user"),
        Some(&string_value("Some(\"ada\")"))
    );
}

#[test]
fn a_number_message_is_sent_as_its_value() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!(message = 5);
    });

    assert_eq!(recorder.log_records()[0]["body"], string_value("5"));
}

#[test]
fn logs_have_the_target_and_code_location() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("order placed");
    });

    let records = recorder.log_records();
    assert_eq!(
        json_attribute(&records[0], "tracing.target"),
        Some(&string_value("flareapp_tracing::tests"))
    );
    assert!(json_attribute(&records[0], "code.file.path").is_some());
    assert!(json_attribute(&records[0], "code.line.number").is_some());
}

#[test]
fn logs_get_one_scope_for_each_target() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!(target: "shop::billing", "invoice sent");
        tracing::info!("order placed");
        tracing::info!(target: "shop::billing", "invoice paid");
    });

    let scopes: Vec<_> = scope_logs(&recorder)
        .iter()
        .map(|entry| {
            let count = entry["logRecords"].as_array().map_or(0, Vec::len);

            (entry["scope"]["name"].clone(), count)
        })
        .collect();
    assert_eq!(
        scopes,
        [
            (json!("shop::billing"), 2),
            (json!("flareapp_tracing::tests"), 1),
        ]
    );
}

#[test]
fn logs_have_the_entry_point_of_the_nested_scope() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        flareapp_core::configure_scope(|scope| {
            scope.set_entry_point(
                flareapp_core::EntryPoint::web("https://shop.test/users/7")
                    .handler_identifier("GET /users/{id}"),
            );
        });
        tracing::info!("user shown");
    });

    let records = recorder.log_records();
    assert_eq!(
        json_attribute(&records[0], "flare.entry_point.type"),
        Some(&string_value("web"))
    );
    assert_eq!(
        json_attribute(&records[0], "flare.entry_point.handler.identifier"),
        Some(&string_value("GET /users/{id}"))
    );
}

/// Runs `work` in the `consumer` span of a job, as the OpenTelemetry messaging
/// conventions describe it.
fn in_job<W: FnOnce()>(work: W) {
    let _job = tracing::info_span!(
        "handle_order_message",
        otel.kind = "consumer",
        messaging.destination.name = "orders",
    )
    .entered();
    work();
}

/// Returns the entry point attributes of a log record or span: type, value,
/// handler identifier and handler type.
fn entry_point(record: &Value) -> [Option<&Value>; 4] {
    [
        "flare.entry_point.type",
        "flare.entry_point.value",
        "flare.entry_point.handler.identifier",
        "flare.entry_point.handler.type",
    ]
    .map(|key| json_attribute(record, key))
}

#[test]
fn logs_in_a_consumer_span_belong_to_the_job() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        in_job(|| tracing::info!("order paid"));
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0]),
        [
            Some(&string_value("queue")),
            Some(&string_value("orders")),
            Some(&string_value("handle_order_message")),
            None,
        ]
    );
}

#[test]
fn logs_in_a_server_span_belong_to_the_route() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            http.route = "/users/{id}",
            url.full = "https://shop.test/users/7",
            flare.framework.name = "axum",
        )
        .entered();
        tracing::info!("user shown");
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0]),
        [
            Some(&string_value("web")),
            Some(&string_value("https://shop.test/users/7")),
            Some(&string_value("GET /users/{id}")),
            Some(&string_value("axum_route")),
        ]
    );
}

#[test]
fn a_route_recorded_later_names_the_request() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            url.path = "/users/7",
            http.route = tracing::field::Empty,
        );
        let _entered = request.enter();
        tracing::info!("before routing");
        request.record("http.route", "/users/{id}");
        tracing::info!("after routing");
    });

    let identifiers: Vec<_> = recorder
        .log_records()
        .iter()
        .map(|record| entry_point(record)[2].cloned())
        .collect();
    assert_eq!(
        identifiers,
        [
            Some(string_value("GET /users/7")),
            Some(string_value("GET /users/{id}"))
        ]
    );
}

#[test]
fn a_status_code_recorded_later_keeps_the_route() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            http.route = "/users/{id}",
            url.path = "/users/7",
            http.response.status_code = tracing::field::Empty,
        );
        let _entered = request.enter();
        request.record("http.response.status_code", 200);
        tracing::info!("user shown");
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[2],
        Some(&string_value("GET /users/{id}"))
    );
}

#[test]
fn an_uppercase_server_kind_is_a_web_request() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _request =
            tracing::info_span!("request", otel.kind = "SERVER", url.path = "/users/7",).entered();
        tracing::info!("user shown");
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[0],
        Some(&string_value("web"))
    );
}

#[test]
fn a_mixed_case_consumer_kind_is_a_job() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _job = tracing::info_span!("handle_order_message", otel.kind = "Consumer").entered();
        tracing::info!("order paid");
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[0],
        Some(&string_value("queue"))
    );
}

#[test]
fn logs_in_a_server_span_without_a_url_belong_to_the_process() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _call =
            tracing::info_span!("call", otel.kind = "server", rpc.method = "GetUser",).entered();
        tracing::info!("user shown");
    });

    let executable = flareapp_core::executable_name().map(string_value);
    assert_eq!(
        entry_point(&recorder.log_records()[0]),
        [
            Some(&string_value("cli")),
            Some(&string_value(flareapp_core::command_line())),
            executable.as_ref(),
            Some(&string_value("rust_binary")),
        ]
    );
}

#[test]
fn logs_outside_any_work_belong_to_the_command() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("started");
    });

    let executable = flareapp_core::executable_name().map(string_value);
    assert_eq!(
        entry_point(&recorder.log_records()[0]),
        [
            Some(&string_value("cli")),
            Some(&string_value(flareapp_core::command_line())),
            executable.as_ref(),
            Some(&string_value("rust_binary")),
        ]
    );
}

#[test]
fn the_nested_scope_entry_point_wins_over_the_span() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        flareapp_core::configure_scope(|scope| {
            scope.set_entry_point(flareapp_core::EntryPoint::queue("send-invoice"));
        });
        in_job(|| tracing::info!("order paid"));
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[2],
        Some(&string_value("send-invoice"))
    );
}

#[test]
fn the_app_wide_entry_point_loses_to_a_job_span() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _global =
            test_support::global_entry_point(flareapp_core::EntryPoint::queue("send-invoice"));
        in_job(|| tracing::info!("order paid"));
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[2],
        Some(&string_value("handle_order_message"))
    );
}

#[test]
fn logs_in_a_command_span_belong_to_the_command() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _import = tracing::info_span!("import", flare.span_type = "command").entered();
        tracing::info!("import started");
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0]),
        [
            Some(&string_value("cli")),
            Some(&string_value(flareapp_core::command_line())),
            Some(&string_value("import")),
            Some(&string_value("rust_command")),
        ]
    );
}

#[test]
fn a_job_inside_a_command_is_still_a_job() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _work = tracing::info_span!("work", flare.span_type = "command").entered();
        in_job(|| tracing::info!("order paid"));
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[2],
        Some(&string_value("handle_order_message"))
    );
}

#[test]
fn otel_name_names_the_command() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let _import = tracing::info_span!(
            "run",
            otel.name = "import orders",
            flare.span_type = "command",
        )
        .entered();
        tracing::info!("import started");
    });

    assert_eq!(
        entry_point(&recorder.log_records()[0])[2],
        Some(&string_value("import orders"))
    );
}

/// Returns the root span of a trace with one `import` command span.
fn command_root_span() -> Value {
    let recorder = run_sampled(1.0, layer(), || {
        let _import = tracing::info_span!("import", flare.span_type = "command").entered();
    });

    recorder.spans()[0].clone()
}

#[test]
fn command_root_spans_get_the_command_as_handler_identifier() {
    assert_eq!(
        entry_point(&command_root_span())[2],
        Some(&string_value("import"))
    );
}

#[test]
fn command_root_spans_get_the_command_handler_type() {
    assert_eq!(
        entry_point(&command_root_span())[3],
        Some(&string_value("rust_command"))
    );
}

#[test]
fn nested_command_spans_have_the_process_command() {
    let recorder = run_sampled(1.0, layer(), || {
        let _main = tracing::info_span!("main").entered();
        let _import = tracing::info_span!("import", flare.span_type = "command").entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        json_attribute(span_named(&spans, "import"), "process.command"),
        Some(&string_value("import"))
    );
}

#[test]
fn command_root_spans_are_commands() {
    assert_eq!(
        json_attribute(&command_root_span(), "flare.span_type"),
        Some(&string_value("command"))
    );
}

#[test]
fn command_root_spans_are_named_after_the_span() {
    assert_eq!(
        json_attribute(&command_root_span(), "process.command"),
        Some(&string_value("import"))
    );
}

/// Reports an error inside a consumer span, and returns the attributes of the report.
fn report_in_a_job() -> Value {
    let recorder = run(layer(), || {
        in_job(|| {
            flareapp_core::current()
                .unwrap()
                .send_report(flareapp_core::Report::new(
                    "my_app::Failed",
                    "failed",
                    std::panic::Location::caller(),
                ));
        });
    });

    recorder.bodies("/v1/errors")[0]["attributes"].clone()
}

#[test]
fn reports_in_a_consumer_span_are_queue_entry_points() {
    assert_eq!(report_in_a_job()["flare.entry_point.type"], "queue");
}

#[test]
fn reports_in_a_consumer_span_belong_to_the_job() {
    assert_eq!(
        report_in_a_job()["flare.entry_point.handler.identifier"],
        "handle_order_message"
    );
}

#[test]
fn error_event_reports_in_a_consumer_span_belong_to_the_job() {
    let recorder = run(layer().report_errors(true), || {
        in_job(|| tracing::error!("payment failed"));
    });

    let attributes = &recorder.bodies("/v1/errors")[0]["attributes"];
    assert_eq!(attributes["flare.entry_point.type"], "queue");
}

#[test]
fn consumer_root_spans_get_the_job_as_entry_point() {
    let recorder = run_sampled(1.0, layer(), || in_job(|| {}));

    assert_eq!(
        entry_point(&recorder.spans()[0]),
        [
            Some(&string_value("queue")),
            Some(&string_value("orders")),
            Some(&string_value("handle_order_message")),
            None,
        ]
    );
}

/// Reports an error after a few events, and returns the events of the report.
fn breadcrumb_events() -> Vec<Value> {
    let recorder = run(layer(), || {
        tracing::debug!("not a breadcrumb");
        tracing::info!(order_id = 7, "checkout started");
        tracing::warn!("payment slow");
        let client = flareapp_core::current().unwrap();
        client.send_report(flareapp_core::Report::new(
            "my_app::Failed",
            "failed",
            std::panic::Location::caller(),
        ));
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

    assert!(
        reports[0]["stacktrace"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("tests.rs")
    );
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

/// `#[instrument(err)]` logs the `Display` text of the error, without a message.
#[test]
fn instrumented_errors_use_the_error_as_the_message() {
    let recorder = run(layer().report_errors(true).send_logs(Level::ERROR), || {
        let _ = call_upstream();
    });

    let report = &recorder.bodies("/v1/errors")[0];
    assert_eq!(report["message"], "connection refused");
    assert_eq!(
        recorder.log_records()[0]["body"],
        string_value("connection refused")
    );
}

#[test]
fn sends_no_traces_when_tracing_is_off() {
    let recorder = run(layer(), || {
        let _span = tracing::info_span!("checkout").entered();
    });

    assert_eq!(recorder.spans(), Vec::<Value>::new());
}

#[test]
fn spans_get_attributes_with_names_from_runtime() {
    let recorder = run_sampled(1.0, layer(), || {
        let span = tracing::info_span!("checkout", order_id = 7);
        let header = "accept";
        span.set_attribute(format!("http.request.header.{header}"), "text/html");
        span.set_attribute("order_id", 8_i64);
        drop(span.entered());
    });

    let spans = recorder.spans();
    let span = span_named(&spans, "checkout");
    assert_eq!(
        json_attribute(span, "http.request.header.accept"),
        Some(&string_value("text/html"))
    );
    assert_eq!(
        json_attribute(span, "order_id"),
        Some(&json!({ "intValue": 8 }))
    );
}

#[test]
fn recorded_errors_fail_the_span_and_add_an_exception_event() {
    let recorder = run_sampled(1.0, layer(), || {
        let span = tracing::info_span!("query");
        span.record_error("Database", "no such table: users");
        drop(span.entered());
    });

    let spans = recorder.spans();
    let query = span_named(&spans, "query");
    assert_eq!(query["status"]["code"], 2);
    assert_eq!(query["status"]["message"], "no such table: users");
    let event = &query["events"][0];
    assert_eq!(event["name"], "Exception - Database");
    assert_eq!(
        json_attribute(event, "exception.message"),
        Some(&string_value("no such table: users"))
    );
    assert_eq!(
        json_attribute(event, "flare.span_event_type"),
        Some(&string_value("exception"))
    );
    assert_eq!(recorder.bodies("/v1/errors").len(), 0);
}

/// Runs a `checkout` root span with a `query` and a `payment` child.
fn checkout_trace() -> Vec<Value> {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout", order_id = 7).entered();
        {
            let _query =
                tracing::info_span!("query", db.statement = "insert into orders").entered();
        }
        let _payment = tracing::info_span!("payment").entered();
    });

    assert_eq!(recorder.bodies("/v1/traces").len(), 1);

    recorder.spans()
}

#[test]
fn sends_all_spans_of_a_trace_in_one_request() {
    assert_eq!(checkout_trace().len(), 3);
}

#[test]
fn child_spans_point_to_their_parent() {
    let spans = checkout_trace();
    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, "query");

    assert!(root["parentSpanId"].is_null());
    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(query["traceId"], root["traceId"]);
}

#[test]
fn spans_are_marked_as_sampled_and_timed() {
    let spans = checkout_trace();
    let root = span_named(&spans, "checkout");

    // Sampled, with a parent that is known not to be remote.
    assert_eq!(root["flags"], 0x101);
    assert!(root["endTimeUnixNano"].as_u64() >= root["startTimeUnixNano"].as_u64());
}

#[test]
fn spans_have_their_source() {
    let spans = checkout_trace();
    let root = span_named(&spans, "checkout");

    assert_eq!(
        json_attribute(root, "target"),
        Some(&string_value(module_path!()))
    );
    assert_eq!(
        json_attribute(root, "code.module.name"),
        Some(&string_value(module_path!()))
    );
    assert!(json_attribute(root, "code.file.path").is_some());
}

#[test]
fn span_fields_become_attributes() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "order_id"),
        Some(&json!({ "intValue": 7 }))
    );
}

#[test]
fn root_spans_are_operations() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "flare.span_type"),
        Some(&string_value("operation"))
    );
}

#[test]
fn operations_use_the_cli_entry_point() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "flare.entry_point.type"),
        Some(&string_value("cli"))
    );
}

#[test]
fn operations_are_listed_under_the_executable() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(
            span_named(&spans, "checkout"),
            "flare.entry_point.handler.identifier"
        ),
        flareapp_core::executable_name().map(string_value).as_ref()
    );
}

#[test]
fn operations_have_no_process_command() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "process.command"),
        None
    );
}

#[test]
fn commands_have_the_process_command() {
    let recorder = run_sampled(1.0, layer(), || {
        let _import = tracing::info_span!("import", flare.span_type = "command").entered();
    });

    assert!(json_attribute(&recorder.spans()[0], "process.command").is_some());
}

#[test]
fn root_spans_of_another_kind_get_no_type() {
    let recorder = run_sampled(1.0, layer(), || {
        let _job = tracing::info_span!("send mail", otel.kind = "consumer").entered();
    });

    assert_eq!(
        json_attribute(&recorder.spans()[0], "flare.span_type"),
        None
    );
}

#[test]
fn query_spans_get_the_query_type() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(span_named(&spans, "query"), "flare.span_type"),
        Some(&string_value("query"))
    );
}

#[test]
fn other_child_spans_get_no_type() {
    let spans = checkout_trace();

    assert_eq!(
        json_attribute(span_named(&spans, "payment"), "flare.span_type"),
        None
    );
}

/// Runs a span that sets its details with the special `otel.*` fields, and returns
/// the span Flare got.
fn otel_request_span() -> Value {
    let recorder = run_sampled(1.0, layer(), || {
        let _request = tracing::info_span!(
            "request",
            otel.name = "GET /orders/{id}",
            otel.kind = "server",
            otel.status_code = "ok",
            http.request.method = "GET",
            url.path = "/orders/7",
        )
        .entered();
    });

    let spans = recorder.spans();

    span_named(&spans, "GET /orders/{id}").clone()
}

#[test]
fn otel_kind_sets_the_span_kind() {
    assert_eq!(otel_request_span()["kind"], 2);
}

#[test]
fn otel_status_code_sets_the_span_status() {
    assert_eq!(otel_request_span()["status"]["code"], 1);
}

#[test]
fn a_status_description_is_not_sent_without_an_error_status() {
    let recorder = run_sampled(1.0, layer(), || {
        let _checkout = tracing::info_span!(
            "checkout",
            otel.status_code = "ok",
            otel.status_description = "the order is paid",
        )
        .entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        span_named(&spans, "checkout")["status"].get("message"),
        None
    );
}

#[test]
fn a_status_description_is_sent_with_an_error_status() {
    let recorder = run_sampled(1.0, layer(), || {
        let _checkout = tracing::info_span!(
            "checkout",
            otel.status_code = "error",
            otel.status_description = "the card was declined",
        )
        .entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        span_named(&spans, "checkout")["status"]["message"],
        "the card was declined"
    );
}

#[test]
fn server_spans_with_a_method_are_requests() {
    assert_eq!(
        json_attribute(&otel_request_span(), "flare.span_type"),
        Some(&string_value("request"))
    );
}

#[test]
fn client_spans_with_a_method_are_http_clients() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _call = tracing::info_span!("call", otel.kind = "client", http.request.method = "GET")
            .entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        json_attribute(span_named(&spans, "call"), "flare.span_type"),
        Some(&string_value("http_client"))
    );
}

#[test]
fn request_spans_use_the_web_entry_point() {
    assert_eq!(
        json_attribute(&otel_request_span(), "flare.entry_point.type"),
        Some(&string_value("web"))
    );
}

#[test]
fn otel_fields_are_not_attributes() {
    assert_eq!(json_attribute(&otel_request_span(), "otel.kind"), None);
}

#[test]
fn request_traces_use_the_url_as_entry_point() {
    let recorder = run_sampled(1.0, layer(), || {
        let _request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            url.full = "https://shop.test/orders",
        )
        .entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        json_attribute(&spans[0], "flare.entry_point.value"),
        Some(&string_value("https://shop.test/orders"))
    );
}

/// Runs `work` with tracing on, and returns the first span Flare got.
fn server_root_span<W: FnOnce()>(work: W) -> Value {
    let recorder = run_sampled(1.0, layer(), work);

    recorder.spans()[0].clone()
}

#[test]
fn server_spans_with_only_a_full_url_use_its_path_as_identifier() {
    let span = server_root_span(|| {
        let _request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            url.full = "https://shop.test/users/7?tab=orders",
        )
        .entered();
    });

    assert_eq!(entry_point(&span)[2], Some(&string_value("GET /users/7")));
}

#[test]
fn routes_without_a_framework_have_no_handler_type() {
    let span = server_root_span(|| {
        let _request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            http.route = "/users/{id}",
            url.path = "/users/7",
        )
        .entered();
    });

    assert_eq!(
        entry_point(&span)[2..],
        [Some(&string_value("GET /users/{id}")), None]
    );
}

#[test]
fn routes_with_a_framework_have_a_route_handler_type() {
    let span = server_root_span(|| {
        let _request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.route = "/users/{id}",
            url.path = "/users/7",
            flare.framework.name = "axum",
        )
        .entered();
    });

    assert_eq!(entry_point(&span)[3], Some(&string_value("axum_route")));
}

/// Runs a root span the way the middleware does: inside the scope of the
/// request, which sets the entry point `query GetUser`. `close_inside` decides
/// whether the span closes before the scope ends.
fn root_span_in_a_scope(close_inside: bool) -> Value {
    server_root_span(|| {
        let span = tracing::info_span!("request", otel.kind = "server", url.path = "/graphql");
        let span = flareapp_core::with_scope(
            |_| {},
            || {
                let entered = span.enter();
                flareapp_core::configure_scope(|scope| {
                    scope.set_entry_point(
                        flareapp_core::EntryPoint::web("https://shop.test/graphql")
                            .handler_identifier("query GetUser"),
                    );
                });
                drop(entered);

                if close_inside {
                    drop(span);
                    None
                } else {
                    Some(span)
                }
            },
        );
        drop(span);
    })
}

#[test]
fn root_spans_get_the_entry_point_of_the_scope_they_exited_from() {
    assert_eq!(
        entry_point(&root_span_in_a_scope(false))[2],
        Some(&string_value("query GetUser"))
    );
}

#[test]
fn root_spans_closed_inside_their_scope_get_its_entry_point() {
    assert_eq!(
        entry_point(&root_span_in_a_scope(true))[2],
        Some(&string_value("query GetUser"))
    );
}

#[test]
fn root_spans_use_the_closest_entry_point_of_a_parent_that_is_not_traced() {
    let span = server_root_span(|| {
        let _job = tracing::debug_span!("consume", otel.kind = "consumer").entered();
        let _root = tracing::info_span!("handle").entered();
    });

    assert_eq!(entry_point(&span)[0], Some(&string_value("queue")));
}

#[test]
fn other_traces_use_the_command_line_as_entry_point() {
    let recorder = run_sampled(1.0, layer(), || {
        let _import = tracing::info_span!("import").entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        json_attribute(&spans[0], "flare.entry_point.value"),
        Some(&string_value(flareapp_core::command_line()))
    );
}

#[test]
fn an_explicit_span_type_wins() {
    let recorder = run_sampled(1.0, layer(), || {
        let _job = tracing::info_span!("send mail", flare.span_type = "job").entered();
    });

    let spans = recorder.spans();
    assert_eq!(
        json_attribute(&spans[0], "flare.span_type"),
        Some(&string_value("job"))
    );
}

#[test]
fn fields_recorded_later_become_attributes() {
    let recorder = run_sampled(1.0, layer(), || {
        let span = tracing::info_span!("request", status = tracing::field::Empty);
        span.record("status", 200);
    });

    let spans = recorder.spans();
    assert_eq!(
        json_attribute(&spans[0], "status"),
        Some(&json!({ "intValue": 200 }))
    );
}

#[test]
fn events_in_a_span_become_log_span_events() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::info!(order_id = 7, "order placed");
    });

    let spans = recorder.spans();
    let event = &spans[0]["events"][0];
    assert_eq!(event["name"], "Log entry");
    assert_eq!(
        json_attribute(event, "flare.span_event_type"),
        Some(&string_value("log"))
    );
    assert_eq!(
        json_attribute(event, "log.message"),
        Some(&string_value("order placed"))
    );
}

#[test]
fn error_events_mark_the_span_as_failed() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::error!("payment failed");
    });

    let spans = recorder.spans();
    assert_eq!(
        spans[0]["status"],
        json!({ "code": 2, "message": "payment failed" })
    );
}

#[test]
fn an_explicit_status_is_not_overwritten_by_errors() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout", otel.status_code = "ok").entered();
        tracing::error!("payment failed");
    });

    let spans = recorder.spans();
    assert_eq!(spans[0]["status"]["code"], 1);
}

#[test]
fn logs_in_a_span_carry_its_trace_ids() {
    let recorder = run_sampled(1.0, layer().send_logs(Level::INFO), || {
        let _root = tracing::info_span!("checkout").entered();
        tracing::info!("order placed");
    });

    let spans = recorder.spans();
    let records = recorder.log_records();
    assert_eq!(records[0]["traceId"], spans[0]["traceId"]);
    assert_eq!(records[0]["spanId"], spans[0]["spanId"]);
    assert_eq!(records[0]["flags"], 1);
}

/// Sends an unhandled report inside a span. Returns the span Flare got, and the id
/// of the report.
fn span_with_unhandled_report() -> (Value, String) {
    let mut id = None;
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let client = flareapp_core::current().unwrap();
        let mut report = flareapp_core::Report::new(
            "my_app::PaymentFailed",
            "payment failed",
            std::panic::Location::caller(),
        );
        report.set_handled(false);
        id = client.send_report(report);
    });

    (recorder.spans()[0].clone(), id.unwrap().to_string())
}

#[test]
fn reports_in_a_span_become_exception_events() {
    let (span, _) = span_with_unhandled_report();
    let event = &span["events"][0];

    assert_eq!(event["name"], "Exception - my_app::PaymentFailed");
    assert_eq!(
        json_attribute(event, "flare.span_event_type"),
        Some(&string_value("exception"))
    );
}

#[test]
fn exception_events_have_the_handled_flag() {
    let (span, _) = span_with_unhandled_report();

    assert_eq!(
        json_attribute(&span["events"][0], "exception.handled"),
        Some(&json!({ "boolValue": false }))
    );
}

#[test]
fn exception_events_have_the_report_id() {
    let (span, id) = span_with_unhandled_report();

    assert_eq!(
        json_attribute(&span["events"][0], "exception.id"),
        Some(&string_value(&id))
    );
}

#[test]
fn unhandled_reports_mark_the_span_as_failed() {
    let (span, _) = span_with_unhandled_report();

    assert_eq!(span["status"]["code"], 2);
}

/// Continues a remote trace in a `request` span with a `call` child. Returns the
/// spans Flare got, and the `traceparent` that `call` sends.
fn continued_trace() -> (Vec<Value>, Option<String>) {
    let traceparent = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";
    let mut outgoing = None;

    let recorder = run_sampled(0.0001, layer(), || {
        let root = tracing::info_span!("request");
        assert!(root.set_parent_from_traceparent(traceparent));
        let _root = root.entered();
        let _call = tracing::info_span!("call").entered();
        outgoing = current_traceparent();
    });

    (recorder.spans(), outgoing)
}

#[test]
fn continues_the_trace_of_an_incoming_request() {
    let (spans, _) = continued_trace();
    let root = span_named(&spans, "request");

    assert_eq!(root["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
}

#[test]
fn the_incoming_span_becomes_the_parent_of_the_root() {
    let (spans, _) = continued_trace();

    assert_eq!(
        span_named(&spans, "request")["parentSpanId"],
        "051a2b3c4d5e6f70"
    );
}

#[test]
fn a_root_with_an_incoming_parent_is_flagged_as_remote() {
    let (spans, _) = continued_trace();

    // Sampled, with a parent that is known to be remote.
    assert_eq!(span_named(&spans, "request")["flags"], 0x301);
}

#[test]
fn children_of_a_continued_trace_have_a_local_parent() {
    let (spans, _) = continued_trace();

    assert_eq!(span_named(&spans, "call")["flags"], 0x101);
}

#[test]
fn outgoing_traceparents_point_to_the_current_span() {
    let (spans, outgoing) = continued_trace();
    let call = span_named(&spans, "call");

    assert_eq!(
        outgoing,
        Some(format!(
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-{}-01",
            call["spanId"].as_str().unwrap()
        ))
    );
}

#[test]
fn a_remote_parent_is_ignored_once_the_root_has_children() {
    let mut accepted = true;

    run_sampled(1.0, layer(), || {
        let root = tracing::info_span!("request");
        let _call = tracing::info_span!(parent: &root, "call");
        accepted = root
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}

/// Like a job that reads its message from the database, and then continues the
/// trace of the service that sent the message. The tiny sample rate keeps the
/// root span from being sampled on its own.
#[test]
fn an_unsampled_root_takes_a_remote_parent_after_a_sqlx_query() {
    let mut accepted = false;

    run_sampled(f64::MIN_POSITIVE, layer(), || {
        let root = tracing::info_span!("job").entered();
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        accepted = root
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(accepted);
}

#[test]
fn a_child_span_cannot_take_a_remote_parent() {
    let mut accepted = true;

    run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("request").entered();
        accepted = tracing::info_span!("call")
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}

#[test]
fn an_unsampled_caller_turns_the_trace_off() {
    let traceparent = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-00";

    let recorder = run_sampled(1.0, layer(), || {
        let root = tracing::info_span!("request");
        root.set_parent_from_traceparent(traceparent);
        let _root = root.entered();
    });

    assert_eq!(recorder.spans(), Vec::<Value>::new());
}

#[test]
fn keeps_at_most_1024_spans_per_trace() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("import").entered();
        for _ in 0..1100 {
            let _row = tracing::info_span!("row").entered();
        }
    });

    assert_eq!(recorder.spans().len(), 1024);
}

/// Runs a `checkout` root span with a DEBUG `cache` span and an INFO `payment`
/// span inside it, like a dependency's span between two spans of the app.
fn trace_with_a_debug_span(layer: FlareLayer) -> Vec<Value> {
    let recorder = run_sampled(1.0, layer, || {
        let _root = tracing::info_span!("checkout").entered();
        let _cache = tracing::debug_span!("cache").entered();
        let _payment = tracing::info_span!("payment").entered();
    });

    recorder.spans()
}

#[test]
fn debug_spans_are_not_sent_by_default() {
    let names: Vec<Value> = trace_with_a_debug_span(layer())
        .iter()
        .map(|span| span["name"].clone())
        .collect();

    assert_eq!(names, ["payment", "checkout"]);
}

#[test]
fn spans_inside_a_skipped_span_get_its_parent() {
    let spans = trace_with_a_debug_span(layer());
    let root = span_named(&spans, "checkout");
    let payment = span_named(&spans, "payment");

    assert_eq!(payment["parentSpanId"], root["spanId"]);
}

#[test]
fn sends_spans_from_the_chosen_level() {
    let spans = trace_with_a_debug_span(layer().spans(Level::DEBUG));

    assert_eq!(spans.len(), 3);
}

#[test]
fn spans_inside_a_skipped_root_start_a_trace() {
    let recorder = run_sampled(1.0, layer(), || {
        let _request = tracing::debug_span!("request").entered();
        let _handler = tracing::info_span!("show_user").entered();
    });

    let spans = recorder.spans();
    assert_eq!(spans.len(), 1);
    assert!(span_named(&spans, "show_user")["parentSpanId"].is_null());
}

#[test]
fn events_inside_a_skipped_span_go_to_its_parent() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _cache = tracing::debug_span!("cache").entered();
        tracing::info!("order placed");
    });

    let spans = recorder.spans();
    let event = &span_named(&spans, "checkout")["events"][0];
    assert_eq!(
        json_attribute(event, "log.message"),
        Some(&string_value("order placed"))
    );
}

#[test]
fn reports_inside_a_skipped_span_go_to_its_parent() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _cache = tracing::debug_span!("cache").entered();
        flareapp_core::current()
            .unwrap()
            .send_report(flareapp_core::Report::new(
                "my_app::PaymentFailed",
                "payment failed",
                std::panic::Location::caller(),
            ));
    });

    let spans = recorder.spans();
    let event = &span_named(&spans, "checkout")["events"][0];
    assert_eq!(
        json_attribute(event, "flare.span_event_type"),
        Some(&string_value("exception"))
    );
}

#[test]
fn outgoing_traceparents_inside_a_skipped_span_point_to_its_parent() {
    let mut outgoing = None;
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _cache = tracing::debug_span!("cache").entered();
        outgoing = current_traceparent();
    });

    let spans = recorder.spans();
    let root = span_named(&spans, "checkout");
    let span_id = root["spanId"].as_str().unwrap();
    assert!(outgoing.unwrap().contains(span_id));
}

#[test]
fn a_skipped_span_cannot_take_a_remote_parent() {
    let mut accepted = true;

    run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        accepted = tracing::debug_span!("cache")
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}

/// Sends an event like the one sqlx sends after a query, inside a `checkout` span.
/// `statement` is empty when the SQL fits in the summary, as in sqlx. A slow query
/// is a WARN event with a message.
fn sqlx_query_spans(summary: &str, statement: &str, slow: bool) -> Vec<Value> {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let elapsed = std::time::Duration::from_millis(500);
        if slow {
            tracing::warn!(
                target: "sqlx::query",
                summary,
                db.statement = statement,
                rows_affected = 0_u64,
                rows_returned = 2_u64,
                ?elapsed,
                elapsed_secs = elapsed.as_secs_f64(),
                "slow statement: execution time exceeded alert threshold"
            );
        } else {
            tracing::debug!(
                target: "sqlx::query",
                summary,
                db.statement = statement,
                rows_affected = 0_u64,
                rows_returned = 2_u64,
                ?elapsed,
                elapsed_secs = elapsed.as_secs_f64(),
            );
        }
    });

    recorder.spans()
}

const LONG_QUERY: &str = "SELECT id, name FROM users WHERE id = $1";

fn long_query_spans() -> Vec<Value> {
    sqlx_query_spans(
        "SELECT id, name FROM …",
        &format!("\n\n{LONG_QUERY}\n"),
        false,
    )
}

#[test]
fn sqlx_queries_become_query_spans() {
    let spans = long_query_spans();
    let query = span_named(&spans, LONG_QUERY);

    assert_eq!(query["kind"], 3);
    assert_eq!(
        json_attribute(query, "flare.span_type"),
        Some(&string_value("query"))
    );
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value(LONG_QUERY))
    );
}

#[test]
fn sqlx_query_spans_are_children_of_the_current_span() {
    let spans = long_query_spans();
    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, LONG_QUERY);

    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(query["traceId"], root["traceId"]);
    assert_eq!(query["flags"], 0x101);
}

#[test]
fn sqlx_query_spans_last_as_long_as_the_query() {
    let spans = long_query_spans();
    let query = span_named(&spans, LONG_QUERY);

    let start = query["startTimeUnixNano"].as_u64().unwrap();
    let end = query["endTimeUnixNano"].as_u64().unwrap();
    assert_eq!(end - start, 500_000_000);
}

#[test]
fn sqlx_query_spans_have_the_returned_rows() {
    let spans = long_query_spans();
    let query = span_named(&spans, LONG_QUERY);

    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 2 }))
    );
}

#[test]
fn short_sqlx_queries_use_the_summary() {
    let spans = sqlx_query_spans("SELECT 1", "", false);

    let query = span_named(&spans, "SELECT 1");
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value("SELECT 1"))
    );
}

#[test]
fn slow_sqlx_queries_are_not_also_span_events() {
    let spans = sqlx_query_spans("SELECT 1", "", true);

    let root = span_named(&spans, "checkout");
    assert_eq!(root["events"], json!([]));
    assert_eq!(spans.len(), 2);
}

#[test]
fn sqlx_queries_inside_a_database_span_are_not_doubled() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _query = tracing::info_span!("query", db.system.name = "sqlite").entered();
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
    });

    let spans = recorder.spans();
    assert_eq!(spans.len(), 2);
    assert_eq!(span_named(&spans, "query")["events"], json!([]));
}

#[test]
fn expected_sqlx_queries_are_not_doubled_and_log_to_their_span() {
    let recorder = run_sampled(1.0, layer().send_logs(Level::DEBUG), || {
        let _root = tracing::info_span!("checkout").entered();
        let query = tracing::info_span!("query", db.system.name = "sqlite");
        expect_sqlx_event(&query, "SELECT 1");
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        // A second query with the same SQL was not expected.
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        drop(query);
    });

    let spans = recorder.spans();
    let query = span_named(&spans, "query");
    let records = recorder.log_records();
    assert_eq!(spans.len(), 3, "{spans:#?}");
    assert_eq!(records[0]["spanId"], query["spanId"]);
    assert_ne!(records[1]["spanId"], query["spanId"]);
}

#[test]
fn expected_sqlx_queries_match_without_the_whitespace_around_the_sql() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let query = tracing::info_span!("query", db.system.name = "sqlite");
        expect_sqlx_event(&query, "\n  SELECT 1\n");
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        drop(query);
    });

    let names: Vec<Value> = recorder
        .spans()
        .iter()
        .map(|span| span["name"].clone())
        .collect();
    assert_eq!(names, ["query", "checkout"]);
}

#[test]
fn sqlx_queries_outside_a_trace_send_nothing() {
    let recorder = run_sampled(1.0, layer(), || {
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
    });

    assert_eq!(recorder.spans(), Vec::<Value>::new());
}

#[test]
fn spans_are_still_sent_when_the_layer_is_added_twice() {
    let recorder = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let subscriber = tracing_subscriber::registry().with(layer()).with(layer());
            tracing::subscriber::with_default(subscriber, || {
                tracing::info_span!("checkout").in_scope(|| {});
            });
        },
    );

    let names: Vec<Value> = recorder
        .spans()
        .iter()
        .map(|span| span["name"].clone())
        .collect();

    assert_eq!(names, [json!("checkout")]);
}

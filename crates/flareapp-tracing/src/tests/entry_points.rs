//! The entry point of logs, reports and root spans: the request, job or command
//! that Flare files them under.

use super::*;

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

/// Returns the entry point type of a log record or span, like `web`.
fn entry_point_type(record: &Value) -> Option<&Value> {
    json_attribute(record, "flare.entry_point.type")
}

/// Returns the handler identifier of the entry point of a log record or span,
/// like `GET /users/{id}`.
fn handler_identifier(record: &Value) -> Option<&Value> {
    json_attribute(record, "flare.entry_point.handler.identifier")
}

/// Returns the handler type of the entry point of a log record or span, like
/// `axum_route`.
fn handler_type(record: &Value) -> Option<&Value> {
    json_attribute(record, "flare.entry_point.handler.type")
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
        .map(|record| handler_identifier(record).cloned())
        .collect();
    assert_eq!(
        identifiers,
        [
            Some(string_value("GET /users/7")),
            Some(string_value("GET /users/{id}"))
        ]
    );
}

/// Like the request span of Laravel for Rust, which has no field for the full URL
/// or the framework. The Flare integration adds them with `add_entry_fields`.
#[test]
fn added_entry_fields_give_logs_the_url_and_the_route_handler_type() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        let request = tracing::info_span!(
            "request",
            otel.kind = "server",
            http.request.method = "GET",
            url.path = "/users/7",
            http.route = tracing::field::Empty,
        );
        let _entered = request.enter();
        add_entry_fields(
            &request,
            [
                ("url.full", "https://shop.test/users/7"),
                ("flare.framework.name", "laravel"),
                ("user_agent.original", "curl"),
            ],
        );
        request.record("http.route", "/users/{id}");
        tracing::info!("after routing");
    });

    let record = &recorder.log_records()[0];
    assert_eq!(
        json_attribute(record, "flare.entry_point.value"),
        Some(&string_value("https://shop.test/users/7"))
    );
    assert_eq!(
        handler_identifier(record),
        Some(&string_value("GET /users/{id}"))
    );
    assert_eq!(handler_type(record), Some(&string_value("laravel_route")));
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
        handler_identifier(&recorder.log_records()[0]),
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
        entry_point_type(&recorder.log_records()[0]),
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
        entry_point_type(&recorder.log_records()[0]),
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
        handler_identifier(&recorder.log_records()[0]),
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
        handler_identifier(&recorder.log_records()[0]),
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
        handler_identifier(&recorder.log_records()[0]),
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
        handler_identifier(&recorder.log_records()[0]),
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
        handler_identifier(&command_root_span()),
        Some(&string_value("import"))
    );
}

#[test]
fn command_root_spans_get_the_command_handler_type() {
    assert_eq!(
        handler_type(&command_root_span()),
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
fn command_root_spans_have_the_span_name_as_process_command() {
    assert_eq!(
        json_attribute(&command_root_span(), "process.command"),
        Some(&string_value("import"))
    );
}

/// Reports an error inside a consumer span, and returns the attributes of the report.
fn report_in_a_job() -> Value {
    let recorder = run(layer(), || {
        in_job(|| {
            send(payment_failed());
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

    assert_eq!(
        handler_identifier(&span),
        Some(&string_value("GET /users/7"))
    );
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
        (handler_identifier(&span), handler_type(&span)),
        (Some(&string_value("GET /users/{id}")), None)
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

    assert_eq!(handler_type(&span), Some(&string_value("axum_route")));
}

/// Returns a `request` root span of a GraphQL server.
fn graphql_request() -> tracing::Span {
    tracing::info_span!("request", otel.kind = "server", url.path = "/graphql")
}

/// Enters `span` and sets the entry point `query GetUser` on the current scope,
/// like a handler that names the GraphQL operation of the request.
fn name_the_operation(span: &tracing::Span) {
    let _entered = span.enter();
    flareapp_core::configure_scope(|scope| {
        scope.set_entry_point(
            flareapp_core::EntryPoint::web("https://shop.test/graphql")
                .handler_identifier("query GetUser"),
        );
    });
}

/// Runs a root span the way the middleware does: the handler runs in the scope
/// of the request and names the operation. The span closes after the scope ends.
fn root_span_closed_after_its_scope() -> Value {
    server_root_span(|| {
        let span = graphql_request();
        flareapp_core::with_scope(|_| {}, || name_the_operation(&span));
        drop(span);
    })
}

/// Like [`root_span_closed_after_its_scope`], but the span closes before the
/// scope ends.
fn root_span_closed_inside_its_scope() -> Value {
    server_root_span(|| {
        let span = graphql_request();
        flareapp_core::with_scope(
            |_| {},
            || {
                name_the_operation(&span);
                drop(span);
            },
        );
    })
}

#[test]
fn root_spans_get_the_entry_point_of_the_scope_they_exited_from() {
    assert_eq!(
        handler_identifier(&root_span_closed_after_its_scope()),
        Some(&string_value("query GetUser"))
    );
}

#[test]
fn root_spans_closed_inside_their_scope_get_its_entry_point() {
    assert_eq!(
        handler_identifier(&root_span_closed_inside_its_scope()),
        Some(&string_value("query GetUser"))
    );
}

#[test]
fn root_spans_use_the_closest_entry_point_of_a_parent_that_is_not_traced() {
    let span = server_root_span(|| {
        let _job = tracing::debug_span!("consume", otel.kind = "consumer").entered();
        let _root = tracing::info_span!("handle").entered();
    });

    assert_eq!(entry_point_type(&span), Some(&string_value("queue")));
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

//! Traces: which spans the layer sends, and what each OTLP span holds.

use super::*;

#[test]
fn are_not_sent_when_tracing_is_off() {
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

/// Runs a `query` span that records an error. Returns what the Flare client sent.
fn recorded_error() -> FakeTransport {
    run_sampled(1.0, layer(), || {
        let span = tracing::info_span!("query");
        span.record_error("Database", "no such table: users");
        drop(span.entered());
    })
}

#[test]
fn recorded_errors_fail_the_span() {
    let spans = recorded_error().spans();

    assert_eq!(
        span_named(&spans, "query")["status"],
        json!({ "code": 2, "message": "no such table: users" })
    );
}

#[test]
fn recorded_errors_add_an_exception_event() {
    let spans = recorded_error().spans();

    let event = &span_named(&spans, "query")["events"][0];
    assert_eq!(
        (
            &event["name"],
            json_attribute(event, "flare.span_event_type"),
            json_attribute(event, "exception.message"),
        ),
        (
            &json!("Exception - Database"),
            Some(&string_value("exception")),
            Some(&string_value("no such table: users")),
        )
    );
}

#[test]
fn recorded_errors_send_no_report() {
    assert_eq!(recorded_error().bodies("/v1/errors"), Vec::<Value>::new());
}

/// Runs a `checkout` root span with a `query` and a `payment` child. Returns what
/// the Flare client sent.
fn checkout_trace() -> FakeTransport {
    run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout", order_id = 7).entered();
        {
            let _query =
                tracing::info_span!("query", db.statement = "insert into orders").entered();
        }
        let _payment = tracing::info_span!("payment").entered();
    })
}

#[test]
fn sends_all_spans_of_a_trace_in_one_request() {
    let recorder = checkout_trace();

    assert_eq!(
        (recorder.bodies("/v1/traces").len(), recorder.spans().len()),
        (1, 3)
    );
}

#[test]
fn root_spans_have_no_parent() {
    let spans = checkout_trace().spans();

    assert_eq!(span_named(&spans, "checkout")["parentSpanId"], Value::Null);
}

#[test]
fn child_spans_point_to_their_parent() {
    let spans = checkout_trace().spans();
    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, "query");

    assert_eq!(
        (&query["traceId"], &query["parentSpanId"]),
        (&root["traceId"], &root["spanId"])
    );
}

#[test]
fn spans_are_marked_as_sampled() {
    let spans = checkout_trace().spans();

    // Sampled, with a parent that is known not to be remote.
    assert_eq!(span_named(&spans, "checkout")["flags"], 0x101);
}

#[test]
fn spans_end_after_they_start() {
    let spans = checkout_trace().spans();
    let root = span_named(&spans, "checkout");

    let start = root["startTimeUnixNano"].as_u64().unwrap();
    let end = root["endTimeUnixNano"].as_u64().unwrap();
    assert!(end >= start, "the span starts at {start} and ends at {end}");
}

#[test]
fn spans_have_their_target() {
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "target"),
        Some(&string_value(module_path!()))
    );
}

#[test]
fn spans_have_their_module() {
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "code.module.name"),
        Some(&string_value(module_path!()))
    );
}

#[test]
fn spans_have_their_file() {
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "code.file.path"),
        Some(&string_value(file!()))
    );
}

#[test]
fn span_fields_become_attributes() {
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "order_id"),
        Some(&json!({ "intValue": 7 }))
    );
}

#[test]
fn root_spans_are_operations() {
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "flare.span_type"),
        Some(&string_value("operation"))
    );
}

#[test]
fn operations_use_the_cli_entry_point() {
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "flare.entry_point.type"),
        Some(&string_value("cli"))
    );
}

#[test]
fn operations_are_listed_under_the_executable() {
    let spans = checkout_trace().spans();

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
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "checkout"), "process.command"),
        None
    );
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
    let spans = checkout_trace().spans();

    assert_eq!(
        json_attribute(span_named(&spans, "query"), "flare.span_type"),
        Some(&string_value("query"))
    );
}

#[test]
fn other_child_spans_get_no_type() {
    let spans = checkout_trace().spans();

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

/// Sends an unhandled report inside a span. Returns the span Flare got, and the id
/// of the report.
fn span_with_unhandled_report() -> (Value, String) {
    let mut id = None;
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let mut report = payment_failed();
        report.set_handled(false);
        id = send(report);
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

/// Runs `work` with a layer that reports `error!` events. Returns the spans and
/// the error reports that Flare received.
fn error_event_in_spans<W: FnOnce()>(work: W) -> (Vec<Value>, Vec<Value>) {
    let recorder = run_sampled(1.0, layer().report_errors(true), work);

    (recorder.spans(), recorder.bodies("/v1/errors"))
}

/// Returns the events of `span` that have the type `exception`.
fn exception_events(span: &Value) -> Vec<&Value> {
    span["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            json_attribute(event, "flare.span_event_type") == Some(&string_value("exception"))
        })
        .collect()
}

#[test]
fn error_events_in_a_span_become_exception_events() {
    let (spans, reports) = error_event_in_spans(|| {
        let _root = tracing::info_span!("checkout").entered();
        tracing::error!("payment failed");
    });
    let events = exception_events(&spans[0]);

    assert_eq!(events.len(), 1);
    assert_eq!(
        (
            json_attribute(events[0], "exception.id"),
            json_attribute(events[0], "exception.type"),
        ),
        (
            Some(&string_value(reports[0]["trackingUuid"].as_str().unwrap())),
            Some(&string_value(
                reports[0]["exceptionClass"].as_str().unwrap()
            )),
        )
    );
}

#[test]
fn error_events_with_a_parent_put_the_exception_on_that_span() {
    let (spans, _) = error_event_in_spans(|| {
        let other = tracing::info_span!("other");
        let _root = tracing::info_span!("checkout").entered();
        tracing::error!(parent: &other, "payment failed");
    });

    assert_eq!(
        (
            exception_events(span_named(&spans, "other")).len(),
            exception_events(span_named(&spans, "checkout")).len(),
        ),
        (1, 0)
    );
}

#[test]
fn a_report_that_did_not_fit_in_a_full_queue_adds_no_exception_event() {
    let _serial = test_support::serial();
    let transport = FakeTransport::default();
    let gate = GatedTransport::new(&transport);
    let flare = flareapp_core::init(
        flareapp_core::Config::new()
            .api_key("secret")
            .otlp_protocol(flareapp_core::OtlpProtocol::HttpJson)
            .traces_sample_rate(1.0)
            .queue_capacity(1)
            .batch_size(1)
            .transport(gate.clone()),
    );
    let client = flareapp_core::current().unwrap();
    let subscriber = tracing_subscriber::registry().with(layer());

    let id = tracing::subscriber::with_default(subscriber, || {
        let _root = tracing::info_span!("checkout").entered();
        // The worker thread is stuck on the first log, and the second log fills the queue.
        client.send_log("shop", test_support::log("one"));
        transport.wait_for_requests(1, secs(2));
        client.send_log("shop", test_support::log("two"));
        let id = send(payment_failed());
        // The queue needs room for the trace of `checkout`.
        gate.open();
        assert!(flareapp_core::flush(secs(2)));

        id
    });
    assert!(flareapp_core::flush(secs(2)));
    drop(flare);

    let spans = transport.spans();
    assert_eq!(id, None);
    assert_eq!(exception_events(span_named(&spans, "checkout")).len(), 0);
}

#[test]
fn unhandled_reports_mark_the_span_as_failed() {
    let (span, _) = span_with_unhandled_report();

    assert_eq!(span["status"]["code"], 2);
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
    let names = span_names(&trace_with_a_debug_span(layer()));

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
    assert_eq!(span_named(&spans, "show_user")["parentSpanId"], Value::Null);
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
        send(payment_failed());
    });

    let spans = recorder.spans();
    let event = &span_named(&spans, "checkout")["events"][0];
    assert_eq!(
        json_attribute(event, "flare.span_event_type"),
        Some(&string_value("exception"))
    );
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

    let names = span_names(&recorder.spans());

    assert_eq!(names, [json!("checkout")]);
}

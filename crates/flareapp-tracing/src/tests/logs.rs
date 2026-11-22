//! Log records: which events become logs, and what a log record holds.

use super::*;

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
fn are_not_sent_by_default() {
    let recorder = run(layer(), || tracing::info!("order placed"));

    assert_eq!(recorder.log_records(), Vec::<Value>::new());
}

#[test]
fn are_sent_from_the_chosen_level() {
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
fn get_the_otlp_severity() {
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
fn keep_the_types_of_their_fields() {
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
fn have_the_target() {
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("order placed");
    });

    assert_eq!(
        json_attribute(&recorder.log_records()[0], "tracing.target"),
        Some(&string_value(module_path!()))
    );
}

#[test]
fn have_the_code_location() {
    let line = line!() + 2;
    let recorder = run(layer().send_logs(Level::INFO), || {
        tracing::info!("order placed");
    });

    let record = &recorder.log_records()[0];
    assert_eq!(
        (
            json_attribute(record, "code.file.path"),
            json_attribute(record, "code.line.number")
        ),
        (
            Some(&string_value(file!())),
            Some(&json!({ "intValue": line }))
        )
    );
}

#[test]
fn get_one_scope_for_each_target() {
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
        [(json!("shop::billing"), 2), (json!(module_path!()), 1),]
    );
}

#[test]
fn in_a_span_carry_its_trace_ids() {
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

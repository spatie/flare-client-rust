//! The query spans that the layer makes from the query events of sqlx.

use super::*;

/// Sends a DEBUG event like the one sqlx sends after a query, inside a
/// `checkout` span. Returns the spans that the Flare client sent. `statement` is
/// empty when the SQL fits in the summary, as in sqlx.
fn debug_query_spans(summary: &str, statement: &str) -> Vec<Value> {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let elapsed = std::time::Duration::from_millis(500);
        tracing::debug!(
            target: "sqlx::query",
            summary,
            db.statement = statement,
            rows_affected = 0_u64,
            rows_returned = 2_u64,
            ?elapsed,
            elapsed_secs = elapsed.as_secs_f64(),
        );
    });

    recorder.spans()
}

/// Sends the WARN event with a message that sqlx sends after a slow `SELECT 1`
/// query, inside a `checkout` span. Returns the spans that the Flare client sent.
fn slow_query_spans() -> Vec<Value> {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let elapsed = std::time::Duration::from_millis(500);
        tracing::warn!(
            target: "sqlx::query",
            summary = "SELECT 1",
            db.statement = "",
            rows_affected = 0_u64,
            rows_returned = 2_u64,
            ?elapsed,
            elapsed_secs = elapsed.as_secs_f64(),
            "slow statement: execution time exceeded alert threshold"
        );
    });

    recorder.spans()
}

const LONG_QUERY: &str = "SELECT id, name FROM users WHERE id = $1";

fn long_query_spans() -> Vec<Value> {
    debug_query_spans("SELECT id, name FROM …", &format!("\n\n{LONG_QUERY}\n"))
}

#[test]
fn become_query_spans() {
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
fn are_children_of_the_current_span() {
    let spans = long_query_spans();
    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, LONG_QUERY);

    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(query["traceId"], root["traceId"]);
    assert_eq!(query["flags"], 0x101);
}

#[test]
fn last_as_long_as_the_query() {
    let spans = long_query_spans();
    let query = span_named(&spans, LONG_QUERY);

    let start = query["startTimeUnixNano"].as_u64().unwrap();
    let end = query["endTimeUnixNano"].as_u64().unwrap();
    assert_eq!(end - start, 500_000_000);
}

#[test]
fn have_the_returned_rows() {
    let spans = long_query_spans();
    let query = span_named(&spans, LONG_QUERY);

    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 2 }))
    );
}

#[test]
fn that_are_short_use_the_summary() {
    let spans = debug_query_spans("SELECT 1", "");

    let query = span_named(&spans, "SELECT 1");
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value("SELECT 1"))
    );
}

#[test]
fn that_are_slow_become_query_spans() {
    let names: Vec<Value> = slow_query_spans()
        .iter()
        .map(|span| span["name"].clone())
        .collect();

    assert_eq!(names, ["SELECT 1", "checkout"]);
}

#[test]
fn that_are_slow_are_not_also_span_events() {
    let spans = slow_query_spans();

    assert_eq!(span_named(&spans, "checkout")["events"], json!([]));
}

#[test]
fn inside_a_database_span_are_not_doubled() {
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _query = tracing::info_span!("query", db.system.name = "sqlite").entered();
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
    });

    let spans = recorder.spans();
    assert_eq!(spans.len(), 2);
    assert_eq!(span_named(&spans, "query")["events"], json!([]));
}

/// Runs a `flareapp-sqlx` query span that expects the sqlx event of `SELECT 1`,
/// then sends that event twice. The second event is a second query with the same
/// SQL, which the span did not expect. Returns what the Flare client sent.
fn expected_query_sent_twice() -> FakeTransport {
    run_sampled(1.0, layer().send_logs(Level::DEBUG), || {
        let _root = tracing::info_span!("checkout").entered();
        let query = tracing::info_span!("query", db.system.name = "sqlite");
        expect_sqlx_event(&query, "SELECT 1");
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        drop(query);
    })
}

#[test]
fn that_are_expected_are_not_doubled() {
    let names: Vec<Value> = expected_query_sent_twice()
        .spans()
        .iter()
        .map(|span| span["name"].clone())
        .collect();

    assert_eq!(names, ["SELECT 1", "query", "checkout"]);
}

#[test]
fn that_are_expected_log_to_their_span() {
    let recorder = expected_query_sent_twice();

    let spans = recorder.spans();
    assert_eq!(
        recorder.log_records()[0]["spanId"],
        span_named(&spans, "query")["spanId"]
    );
}

#[test]
fn with_the_same_sql_as_an_expected_query_do_not_log_to_its_span() {
    let recorder = expected_query_sent_twice();

    let spans = recorder.spans();
    assert_ne!(
        recorder.log_records()[1]["spanId"],
        span_named(&spans, "query")["spanId"]
    );
}

#[test]
fn that_are_expected_match_without_the_whitespace_around_the_sql() {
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
fn outside_a_trace_send_nothing() {
    let recorder = run_sampled(1.0, layer(), || {
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
    });

    assert_eq!(recorder.spans(), Vec::<Value>::new());
}

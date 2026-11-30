#![cfg(feature = "sqlite")]

use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Row, Sqlite};
use tracing::Instrument;

use flareapp_core::test_support::{
    self, json_attribute, json_attributes, span_named, string_value,
};

use super::*;

/// Runs `work` with a pool on a new in-memory SQLite database that has a `users`
/// table, inside a `checkout` span. Returns the spans that the Flare client sent.
fn run<F, W>(work: W) -> Vec<Value>
where
    W: FnOnce(Pool<Sqlite>) -> F,
    F: Future<Output = ()>,
{
    run_with(SqlitePoolOptions::new(), work)
}

/// Like [`run`], with a pool made from `options`.
fn run_with<F, W>(options: SqlitePoolOptions, work: W) -> Vec<Value>
where
    W: FnOnce(Pool<Sqlite>) -> F,
    F: Future<Output = ()>,
{
    let transport = test_support::run_traced(
        flareapp_tracing::layer(),
        |config| config,
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                // Each connection has a database of its own in memory.
                let pool = options
                    .max_connections(1)
                    .connect("sqlite::memory:")
                    .await
                    .unwrap();
                sqlx::query("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO users VALUES (7, 'Ada'), (8, 'Grace')")
                    .execute(&pool)
                    .await
                    .unwrap();

                let pool = Pool::from(pool);
                work(pool.clone())
                    .instrument(tracing::info_span!("checkout"))
                    .await;
                // The SQLite worker thread drops its copy of `checkout` just after the
                // last answer. `close` waits for the worker thread, so `checkout`
                // closes before the flush.
                pool.inner().close().await;
            });
        },
    );

    transport.spans()
}

const SELECT: &str = "SELECT name FROM users WHERE id > ?";

/// Runs [`SELECT`] on the pool, and returns the spans that the Flare client sent.
fn select_spans() -> Vec<Value> {
    run(async |pool| {
        sqlx::query(SELECT).bind(1).fetch_all(&pool).await.unwrap();
    })
}

#[test]
fn query_spans_are_children_of_the_current_span() {
    let spans = select_spans();

    let root = span_named(&spans, "checkout");
    assert_eq!(span_named(&spans, SELECT)["parentSpanId"], root["spanId"]);
}

#[test]
fn query_spans_are_client_spans() {
    assert_eq!(span_named(&select_spans(), SELECT)["kind"], 3);
}

#[test]
fn successful_queries_leave_the_span_status_unset() {
    assert_eq!(span_named(&select_spans(), SELECT)["status"]["code"], 0);
}

#[test]
fn queries_on_the_pool_become_query_spans() {
    let spans = select_spans();

    let mut attributes = json_attributes(span_named(&spans, SELECT));
    // The line number changes when the code moves.
    let line = attributes
        .get_mut("code.line.number")
        .expect("the query span has no `code.line.number` attribute");
    *line = json!({ "intValue": "[line]" });

    insta::assert_snapshot!(test_support::snapshot_json(&attributes));
}

#[test]
fn single_row_queries_count_their_row() {
    let spans = run(async |pool| {
        let row = sqlx::query("SELECT name FROM users WHERE id = 7")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>("name"), "Ada");
    });

    let query = span_named(&spans, "SELECT name FROM users WHERE id = 7");
    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 1 }))
    );
}

/// Runs a query on a missing table, and returns the span of that query.
fn failed_query() -> Value {
    let spans = run(async |pool| {
        let result = sqlx::query("SELECT * FROM missing").fetch_all(&pool).await;
        assert!(result.is_err(), "{result:?}");
    });

    span_named(&spans, "SELECT * FROM missing").clone()
}

#[test]
fn failed_queries_mark_the_span_as_failed() {
    assert_eq!(failed_query()["status"]["code"], 2);
}

#[test]
fn failed_queries_get_the_error_code_as_error_type() {
    // SQLite's error code 1 is SQLITE_ERROR.
    assert_eq!(
        json_attribute(&failed_query(), "error.type"),
        Some(&string_value("1"))
    );
}

#[test]
fn failed_queries_get_the_error_code_as_status_code() {
    assert_eq!(
        json_attribute(&failed_query(), "db.response.status_code"),
        Some(&string_value("1"))
    );
}

#[test]
fn failed_queries_add_an_exception_event_with_the_error_kind() {
    let event = &failed_query()["events"][0];

    assert_eq!(
        json_attribute(event, "exception.type"),
        Some(&string_value("Database"))
    );
}

#[test]
fn failed_queries_add_an_exception_event_with_the_error_message() {
    let span = failed_query();

    let message = json_attribute(&span["events"][0], "exception.message")
        .and_then(|message| message["stringValue"].as_str());
    assert!(
        message.is_some_and(|message| message.contains("no such table: missing")),
        "{message:?}"
    );
}

#[test]
fn failed_single_row_queries_mark_the_span_as_failed() {
    let spans = run(async |pool| {
        let result = sqlx::query("SELECT * FROM missing")
            .fetch_optional(&pool)
            .await;
        assert!(result.is_err(), "{result:?}");
    });

    let query = span_named(&spans, "SELECT * FROM missing");
    assert_eq!(query["status"]["code"], 2);
}

#[test]
fn queries_in_a_transaction_become_query_spans() {
    let spans = run(async |pool| {
        let mut transaction = pool.begin().await.unwrap();
        sqlx::query("UPDATE users SET name = ? WHERE id = ?")
            .bind("Ada Lovelace")
            .bind(7)
            .execute(&mut transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    });

    let query = span_named(&spans, "UPDATE users SET name = ? WHERE id = ?");
    assert_eq!(
        (
            json_attribute(query, "db.system.name"),
            json_attribute(query, "db.response.returned_rows")
        ),
        (
            Some(&string_value("sqlite")),
            Some(&json!({ "intValue": 0 }))
        )
    );
}

#[test]
fn queries_on_an_acquired_connection_become_query_spans() {
    let spans = run(async |pool| {
        let mut connection = pool.acquire().await.unwrap();
        sqlx::query("SELECT 1")
            .fetch_all(&mut connection)
            .await
            .unwrap();
    });

    let query = span_named(&spans, "SELECT 1");
    assert_eq!(
        json_attribute(query, "db.system.name"),
        Some(&string_value("sqlite"))
    );
}

#[test]
fn sqlite_spans_have_no_server() {
    let spans = run(async |pool| {
        sqlx::query("SELECT 1").fetch_all(&pool).await.unwrap();
    });

    let query = span_named(&spans, "SELECT 1");
    assert_eq!(
        (
            json_attribute(query, "db.namespace"),
            json_attribute(query, "server.address"),
            json_attribute(query, "server.port")
        ),
        (None, None, None)
    );
}

/// Runs `SELECT 1` while the only connection of the pool is busy, so the query
/// times out before it runs. Returns the span of that query.
fn timed_out_query() -> Value {
    let options = SqlitePoolOptions::new().acquire_timeout(std::time::Duration::from_millis(50));
    let spans = run_with(options, async |pool| {
        let _busy = pool.acquire().await.unwrap();
        let result = sqlx::query("SELECT 1").fetch_all(&pool).await;
        assert!(
            matches!(result, Err(sqlx::Error::PoolTimedOut)),
            "{result:?}"
        );
    });

    span_named(&spans, "SELECT 1").clone()
}

#[test]
fn queries_that_fail_before_they_run_have_their_sql() {
    assert_eq!(
        json_attribute(&timed_out_query(), "db.query.text"),
        Some(&string_value("SELECT 1"))
    );
}

#[test]
fn queries_that_fail_before_they_run_mark_the_span_as_failed() {
    assert_eq!(timed_out_query()["status"]["code"], 2);
}

#[test]
fn queries_that_fail_before_they_run_get_the_error_kind_as_error_type() {
    assert_eq!(
        json_attribute(&timed_out_query(), "error.type"),
        Some(&string_value("PoolTimedOut"))
    );
}

#![cfg(feature = "sqlite")]

use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Row, Sqlite};
use tracing::Instrument;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support;

use super::*;

/// Runs `work` with a pool on a new in-memory SQLite database that has a `users`
/// table, inside a `checkout` span. Returns the spans Flare got.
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
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
            tracing::subscriber::with_default(subscriber, || {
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

                    work(Pool::from(pool))
                        .instrument(tracing::info_span!("checkout"))
                        .await;
                });
            });
        },
    );

    transport
        .bodies("/v1/traces")
        .iter()
        .flat_map(|body| {
            body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

fn span_named<'a>(spans: &'a [Value], name: &str) -> &'a Value {
    spans
        .iter()
        .find(|span| span["name"] == name)
        .unwrap_or_else(|| panic!("no span named {name} in {spans:#?}"))
}

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

fn text(value: &str) -> Value {
    json!({ "stringValue": value })
}

const SELECT: &str = "SELECT name FROM users WHERE id > ?";

#[test]
fn queries_on_the_pool_become_query_spans() {
    let spans = run(async |pool| {
        sqlx::query(SELECT).bind(1).fetch_all(&pool).await.unwrap();
    });

    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, SELECT);
    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(query["kind"], 3);
    assert_eq!(query["status"]["code"], 0);
    assert_eq!(attribute(query, "flare.span_type"), Some(&text("query")));
    assert_eq!(attribute(query, "db.system.name"), Some(&text("sqlite")));
    assert_eq!(attribute(query, "db.query.text"), Some(&text(SELECT)));
    assert_eq!(
        attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 2 }))
    );
    assert_eq!(attribute(query, "error.type"), None);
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
        attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 1 }))
    );
}

#[test]
fn failed_queries_mark_the_span_as_failed() {
    let spans = run(async |pool| {
        let result = sqlx::query("SELECT * FROM missing").fetch_all(&pool).await;
        assert!(result.is_err());
    });

    let query = span_named(&spans, "SELECT * FROM missing");
    assert_eq!(query["status"]["code"], 2);
    // SQLite's error code 1 is SQLITE_ERROR.
    assert_eq!(attribute(query, "error.type"), Some(&text("1")));
    assert_eq!(
        attribute(query, "db.response.status_code"),
        Some(&text("1"))
    );

    let event = &query["events"][0];
    assert_eq!(
        attribute(event, "exception.type"),
        Some(&text("sqlx::Error::Database"))
    );
    let message = attribute(event, "exception.message").unwrap()["stringValue"]
        .as_str()
        .unwrap();
    assert!(message.contains("no such table: missing"), "{message}");
}

#[test]
fn failed_single_row_queries_mark_the_span_as_failed() {
    let spans = run(async |pool| {
        let result = sqlx::query("SELECT * FROM missing")
            .fetch_optional(&pool)
            .await;
        assert!(result.is_err());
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
    assert_eq!(attribute(query, "db.system.name"), Some(&text("sqlite")));
    assert_eq!(
        attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 0 }))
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
    assert_eq!(attribute(query, "db.system.name"), Some(&text("sqlite")));
}

#[test]
fn sqlite_spans_have_no_server() {
    let spans = run(async |pool| {
        sqlx::query("SELECT 1").fetch_all(&pool).await.unwrap();
    });

    let query = span_named(&spans, "SELECT 1");
    assert_eq!(attribute(query, "db.namespace"), None);
    assert_eq!(attribute(query, "server.address"), None);
    assert_eq!(attribute(query, "server.port"), None);
}

#[test]
fn queries_that_fail_before_they_run_have_their_sql() {
    let options = SqlitePoolOptions::new().acquire_timeout(std::time::Duration::from_millis(50));
    let spans = run_with(options, async |pool| {
        let _busy = pool.acquire().await.unwrap();
        let result = sqlx::query("SELECT 1").fetch_all(&pool).await;
        assert!(
            matches!(result, Err(sqlx::Error::PoolTimedOut)),
            "{result:?}"
        );
    });

    let query = span_named(&spans, "SELECT 1");
    assert_eq!(attribute(query, "db.query.text"), Some(&text("SELECT 1")));
    assert_eq!(query["status"]["code"], 2);
    assert_eq!(attribute(query, "error.type"), Some(&text("PoolTimedOut")));
}

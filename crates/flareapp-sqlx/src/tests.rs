#![cfg(feature = "sqlite")]

use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Row, Sqlite};
use tracing::Instrument;

use flareapp_core::test_support::{self, json_attribute, span_named, string_value};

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

                work(Pool::from(pool))
                    .instrument(tracing::info_span!("checkout"))
                    .await;
            });
        },
    );

    transport.spans()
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
    assert_eq!(
        json_attribute(query, "flare.span_type"),
        Some(&string_value("query"))
    );
    assert_eq!(
        json_attribute(query, "db.system.name"),
        Some(&string_value("sqlite"))
    );
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value(SELECT))
    );
    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 2 }))
    );
    assert_eq!(json_attribute(query, "error.type"), None);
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

#[test]
fn failed_queries_mark_the_span_as_failed() {
    let spans = run(async |pool| {
        let result = sqlx::query("SELECT * FROM missing").fetch_all(&pool).await;
        assert!(result.is_err());
    });

    let query = span_named(&spans, "SELECT * FROM missing");
    assert_eq!(query["status"]["code"], 2);
    // SQLite's error code 1 is SQLITE_ERROR.
    assert_eq!(
        json_attribute(query, "error.type"),
        Some(&string_value("1"))
    );
    assert_eq!(
        json_attribute(query, "db.response.status_code"),
        Some(&string_value("1"))
    );

    let event = &query["events"][0];
    assert_eq!(
        json_attribute(event, "exception.type"),
        Some(&string_value("Database"))
    );
    let message = json_attribute(event, "exception.message").unwrap()["stringValue"]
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
    assert_eq!(
        json_attribute(query, "db.system.name"),
        Some(&string_value("sqlite"))
    );
    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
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
    assert_eq!(json_attribute(query, "db.namespace"), None);
    assert_eq!(json_attribute(query, "server.address"), None);
    assert_eq!(json_attribute(query, "server.port"), None);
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
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value("SELECT 1"))
    );
    assert_eq!(query["status"]["code"], 2);
    assert_eq!(
        json_attribute(query, "error.type"),
        Some(&string_value("PoolTimedOut"))
    );
}

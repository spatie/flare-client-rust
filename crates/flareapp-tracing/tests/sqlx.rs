//! Checks that the layer reads the query events of the real sqlx. A new sqlx
//! version that renames the fields of its event fails here.

#![expect(clippy::unwrap_used, reason = "a panic is a clear failure in a test")]

use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};
use tracing::Instrument;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, json_attribute, span_named, string_value};

const QUERY: &str = "SELECT name FROM users WHERE id = $1";

/// Runs one query on an in-memory SQLite database, inside a `checkout` span, and
/// returns the spans Flare got. Call it once per test binary: it sets the global
/// subscriber.
fn query_spans() -> Vec<Value> {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0),
        || {
            // Global, like in an app: SQLite runs queries on a thread of its own.
            tracing_subscriber::registry()
                .with(flareapp_tracing::layer())
                .init();

            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            runtime.block_on(
                async {
                    let mut connection =
                        SqliteConnection::connect("sqlite::memory:").await.unwrap();
                    sqlx::query("CREATE TABLE users (id INTEGER, name TEXT)")
                        .execute(&mut connection)
                        .await
                        .unwrap();
                    sqlx::query("INSERT INTO users VALUES (7, 'Ada'), (8, 'Grace')")
                        .execute(&mut connection)
                        .await
                        .unwrap();
                    sqlx::query(QUERY)
                        .bind(7)
                        .fetch_all(&mut connection)
                        .await
                        .unwrap();
                    connection.close().await.unwrap();
                }
                .instrument(tracing::info_span!("checkout")),
            );
        },
    );

    transport.spans()
}

#[test]
fn sqlx_queries_become_query_spans() {
    let spans = query_spans();
    let root = span_named(&spans, "checkout");
    let query = span_named(&spans, QUERY);

    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(
        json_attribute(query, "flare.span_type"),
        Some(&string_value("query"))
    );
    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 1 }))
    );
}

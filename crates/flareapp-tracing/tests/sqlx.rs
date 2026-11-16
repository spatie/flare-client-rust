//! Checks that the layer reads the query events of the real sqlx. A new sqlx
//! version that renames the fields of its event fails here.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a panic is a clear failure in a test"
)]

use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};
use tracing::Instrument;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support;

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

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

#[test]
fn sqlx_queries_become_query_spans() {
    let spans = query_spans();
    let root = spans
        .iter()
        .find(|span| span["name"] == "checkout")
        .unwrap();
    let query = spans.iter().find(|span| span["name"] == QUERY).unwrap();

    assert_eq!(query["parentSpanId"], root["spanId"]);
    assert_eq!(
        attribute(query, "flare.span_type"),
        Some(&json!({ "stringValue": "query" }))
    );
    assert_eq!(
        attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 1 }))
    );
}

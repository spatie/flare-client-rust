//! Checks that the layer reads the query events of the real sqlx. A new sqlx
//! version that renames the fields of its event fails here.

#![expect(clippy::unwrap_used, reason = "a panic is a clear failure in a test")]

use std::sync::LazyLock;

use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};
use tracing::Instrument;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, json_attribute, span_named, string_value};

const QUERY: &str = "SELECT name FROM users WHERE id = $1";

/// The spans that Flare got for one query on an in-memory SQLite database, inside
/// a `checkout` span. The query runs once per test binary, because it sets the
/// global subscriber.
static SPANS: LazyLock<Vec<Value>> = LazyLock::new(|| {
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
            runtime.block_on(async {
                let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
                async {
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
                }
                .instrument(tracing::info_span!("checkout"))
                .await;

                // The SQLite worker thread keeps a copy of the current span until the
                // worker thread takes the next command. `close` runs outside `checkout`,
                // so `checkout` closes before `close` returns and before the flush.
                connection.close().await.unwrap();
            });
        },
    );

    transport.spans()
});

#[test]
fn sqlx_queries_become_query_spans() {
    assert_eq!(
        json_attribute(span_named(&SPANS, QUERY), "flare.span_type"),
        Some(&string_value("query"))
    );
}

#[test]
fn sqlx_queries_are_children_of_the_current_span() {
    let root = span_named(&SPANS, "checkout");

    assert_eq!(span_named(&SPANS, QUERY)["parentSpanId"], root["spanId"]);
}

#[test]
fn sqlx_queries_have_the_returned_rows() {
    assert_eq!(
        json_attribute(span_named(&SPANS, QUERY), "db.response.returned_rows"),
        Some(&json!({ "intValue": 1 }))
    );
}

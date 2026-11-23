//! Checks the query spans with a global subscriber, like in an app.
//!
//! SQLite runs queries on its own worker thread. `with_default` sets the
//! subscriber for the current thread only, so the sqlx events reach the layer
//! only with a global subscriber.

#![cfg(feature = "sqlite")]
#![expect(clippy::unwrap_used, reason = "a panic is a clear failure in a test")]

use std::sync::OnceLock;

use serde_json::Value;
use sqlx::sqlite::SqlitePoolOptions;
use tracing::Instrument;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support::{self, FakeTransport, json_attribute, string_value};

const WRAPPED: &str = "SELECT name FROM users WHERE id = ?";
const UNWRAPPED: &str = "SELECT id FROM users";

/// Runs one query through the wrapper and one on the plain sqlx pool, inside a
/// `checkout` span. Runs once per test binary, because it sets the global
/// subscriber.
fn transport() -> &'static FakeTransport {
    static TRANSPORT: OnceLock<FakeTransport> = OnceLock::new();

    TRANSPORT.get_or_init(|| {
        test_support::run(
            |config| config.traces_sample_rate(1.0),
            || {
                tracing_subscriber::registry()
                    .with(flareapp_tracing::layer().send_logs(tracing::Level::DEBUG))
                    .init();

                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let pool = SqlitePoolOptions::new()
                        .max_connections(1)
                        .connect("sqlite::memory:")
                        .await
                        .unwrap();
                    sqlx::query("CREATE TABLE users (id INTEGER, name TEXT)")
                        .execute(&pool)
                        .await
                        .unwrap();
                    let pool = flareapp_sqlx::Pool::from(pool);

                    async {
                        sqlx::query(WRAPPED).bind(7).fetch_all(&pool).await.unwrap();
                        sqlx::query(UNWRAPPED)
                            .fetch_all(pool.inner())
                            .await
                            .unwrap();
                    }
                    .instrument(tracing::info_span!("checkout"))
                    .await;
                    // The SQLite worker thread drops its copy of `checkout` just after
                    // the last answer. `close` waits for the worker thread, so
                    // `checkout` closes before the flush.
                    pool.inner().close().await;
                });
            },
        )
    })
}

fn spans_named(name: &str) -> Vec<Value> {
    transport()
        .spans()
        .into_iter()
        .filter(|span| span["name"] == name)
        .collect()
}

#[test]
fn wrapped_queries_get_one_span() {
    let spans = spans_named(WRAPPED);

    assert_eq!(spans.len(), 1, "{spans:#?}");
    assert_eq!(
        json_attribute(&spans[0], "db.system.name"),
        Some(&string_value("sqlite"))
    );
}

#[test]
fn unwrapped_queries_still_become_query_spans() {
    let spans = spans_named(UNWRAPPED);

    assert_eq!(spans.len(), 1, "{spans:#?}");
    assert_eq!(
        json_attribute(&spans[0], "flare.span_type"),
        Some(&string_value("query"))
    );
    assert_eq!(json_attribute(&spans[0], "db.system.name"), None);
}

#[test]
fn the_log_of_a_wrapped_query_belongs_to_its_span() {
    let span = &spans_named(WRAPPED)[0];
    let records = transport().log_records();

    let record = records
        .iter()
        .find(|record| {
            json_attribute(record, "summary") == Some(&string_value("SELECT name FROM users …"))
        })
        .unwrap_or_else(|| panic!("no log of the query in {records:#?}"));
    assert_eq!(record["spanId"], span["spanId"]);
}

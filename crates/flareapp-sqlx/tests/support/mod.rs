//! Helpers for the tests against a real database server. Those tests are
//! ignored by default, because they need a server. Run them with
//! `cargo test -p flareapp-sqlx --all-features -- --ignored`, with
//! `FLARE_TEST_POSTGRES_URL` and `FLARE_TEST_MYSQL_URL` set.

use serde_json::{Value, json};
use tracing::Instrument;
use tracing_subscriber::prelude::*;

use flareapp_core::test_support;
use flareapp_sqlx::{Pool, TracedDatabase};

/// Returns the URL of the test database in the environment variable `name`.
pub(crate) fn url(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} to the URL of a test database"))
}

/// Connects with `connect` before the trace starts, then runs `work` with the
/// wrapped pool inside a `checkout` span. Returns the spans that the Flare client
/// sent.
pub(crate) fn run<DB, C, W, F>(connect: C, work: W) -> Vec<Value>
where
    DB: TracedDatabase,
    C: Future<Output = sqlx::Pool<DB>>,
    W: FnOnce(Pool<DB>) -> F,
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
                    let pool = Pool::from(connect.await);
                    work(pool.clone())
                        .instrument(tracing::info_span!("checkout"))
                        .await;
                    pool.inner().close().await;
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

/// Returns the only span named `name`. Fails when there is none, or more than
/// one: a query must not get a span from the wrapper and one from its log event.
pub(crate) fn only_span<'a>(spans: &'a [Value], name: &str) -> &'a Value {
    let named: Vec<&Value> = spans.iter().filter(|span| span["name"] == name).collect();
    assert_eq!(named.len(), 1, "spans named {name} in {spans:#?}");

    named[0]
}

pub(crate) fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

pub(crate) fn text(value: &str) -> Value {
    json!({ "stringValue": value })
}

/// Checks that `span` is a failed query with the SQLSTATE `code`.
pub(crate) fn assert_failed_with(span: &Value, code: &str) {
    assert_eq!(span["status"]["code"], 2);
    assert_eq!(attribute(span, "error.type"), Some(&text(code)));
    assert_eq!(
        attribute(span, "db.response.status_code"),
        Some(&text(code))
    );
    assert_eq!(
        attribute(&span["events"][0], "exception.type"),
        Some(&text("Database"))
    );
}

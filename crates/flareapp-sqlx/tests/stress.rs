//! Runs many SQLite queries at the same time, with a global subscriber, like in
//! an app under load.
//!
//! sqlx-sqlite gives a copy of the current span to its worker thread with each
//! command. A span closes when its last copy is dropped. If the worker thread
//! holds the last copy of a query span, the span closes late, on the worker
//! thread, and its duration is too long. Sentry lost such spans:
//! getsentry/sentry-rust#1354.

#![cfg(feature = "sqlite")]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use sqlx::sqlite::SqlitePoolOptions;
use tracing::Instrument;
use tracing::span::Id;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;

use flareapp_core::test_support;

const TASKS: usize = 16;
const QUERIES_PER_TASK: usize = 200;
const QUERY: &str = "SELECT 1";

/// The number of query spans of `flareapp-sqlx` that closed on a sqlx worker
/// thread.
static CLOSED_ON_WORKER: AtomicUsize = AtomicUsize::new(0);

/// The number of root spans and of query spans in one trace.
#[derive(Debug, Default, PartialEq)]
struct TraceCounts {
    roots: usize,
    queries: usize,
}

/// A layer that counts the query spans that close on a sqlx worker thread.
struct CloseThread;

impl<S> Layer<S> for CloseThread
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_close(&self, id: Id, context: Context<'_, S>) {
        let on_worker = std::thread::current()
            .name()
            .is_some_and(|name| name.starts_with("sqlx-sqlite-worker"));
        let is_query = context
            .span(&id)
            .is_some_and(|span| span.metadata().target().starts_with("flareapp_sqlx"));
        if on_worker && is_query {
            CLOSED_ON_WORKER.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[test]
fn every_trace_keeps_its_query_span_under_load() {
    let transport = test_support::run(
        |config| config.traces_sample_rate(1.0).queue_capacity(100_000),
        || {
            tracing_subscriber::registry()
                .with(flareapp_tracing::layer())
                .with(CloseThread)
                .init();

            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(8)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let pool = SqlitePoolOptions::new()
                    .max_connections(8)
                    .connect("sqlite::memory:")
                    .await
                    .unwrap();
                let pool = flareapp_sqlx::Pool::from(pool);

                let tasks: Vec<_> = (0..TASKS)
                    .map(|_| {
                        let pool = pool.clone();

                        tokio::spawn(async move {
                            for _ in 0..QUERIES_PER_TASK {
                                async {
                                    sqlx::query(QUERY).execute(&pool).await.unwrap();
                                }
                                .instrument(tracing::info_span!("checkout"))
                                .await;
                            }
                        })
                    })
                    .collect();
                for task in tasks {
                    task.await.unwrap();
                }
                // Each SQLite worker thread drops its copy of the last `checkout` just
                // after the last answer. `close` waits for the worker threads, so
                // every `checkout` closes before the flush.
                pool.inner().close().await;
            });
        },
    );

    let mut traces: HashMap<String, TraceCounts> = HashMap::new();
    for span in &transport.spans() {
        let counts = traces
            .entry(span["traceId"].as_str().unwrap().to_owned())
            .or_default();
        if span["name"] == "checkout" {
            counts.roots += 1;
        } else if span["name"] == QUERY {
            counts.queries += 1;
        }
    }
    let complete = TraceCounts {
        roots: 1,
        queries: 1,
    };
    let incomplete = traces
        .values()
        .filter(|counts| **counts != complete)
        .count();
    let closed_on_worker = CLOSED_ON_WORKER.load(Ordering::Relaxed);

    assert_eq!(traces.len(), TASKS * QUERIES_PER_TASK);
    assert_eq!(
        incomplete, 0,
        "traces without exactly one root and one query"
    );
    assert_eq!(
        closed_on_worker, 0,
        "query spans closed on a sqlx worker thread"
    );
}

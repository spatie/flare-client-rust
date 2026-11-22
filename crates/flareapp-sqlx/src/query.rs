//! Creates the `query` span of each query on a [`Pool`](crate::Pool), and fills
//! in the span. The span starts before sqlx runs the query, and closes when the
//! result is in.
//!
//! The query span is never entered, so the query span never becomes the current
//! span. The SQLite driver of sqlx sends a copy of the current span to its worker
//! thread, and a span closes only when its last copy is dropped. If the worker
//! thread holds the last copy of a query span, the query span closes late, on
//! that thread.
//!
//! Because the query span is not entered, the query event of sqlx belongs to the
//! parent span. Without help, the `flareapp-tracing` layer turns that event into a
//! second `query` span. So [`query_span`] calls `expect_sqlx_event`, which tells
//! the layer the SQL of the query span. When the event with that SQL comes in,
//! the layer makes no second span, and links the log line of the event to the
//! query span.

use std::mem;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_core::future::BoxFuture;
use futures_core::stream::{BoxStream, Stream};
use sqlx::error::BoxDynError;
use sqlx::{Database, Either, Execute, Executor, SqlStr};
use tracing::Span;
use tracing::field::Empty;

use flareapp_core::erased_exception_class;
use flareapp_tracing::SpanExt;

use crate::database::DatabaseAttributes;

/// The rows and results that `Executor::fetch_many` returns.
pub(crate) type QueryStream<'e, DB> = BoxStream<
    'e,
    Result<Either<<DB as Database>::QueryResult, <DB as Database>::Row>, sqlx::Error>,
>;

/// Creates the span of a query that runs `sql`.
fn query_span(database: &DatabaseAttributes, sql: &str) -> Span {
    // Like the Flare PHP client, this crate names the span after its SQL. sqlx
    // binds values as parameters, so the SQL has no values in it.
    let span = tracing::info_span!(
        "query",
        otel.name = sql,
        otel.kind = "client",
        db.system.name = database.system,
        db.namespace = database.namespace.as_deref(),
        db.query.text = sql,
        db.response.returned_rows = Empty,
        db.response.status_code = Empty,
        error.type = Empty,
        server.address = database.address.as_deref(),
        server.port = database.port,
    );
    flareapp_tracing::expect_sqlx_event(&span, sql);

    span
}

/// A sqlx query, split into its SQL, statement and arguments before the query
/// runs.
///
/// `Execute::sql` takes the query by value, and sqlx calls it only when the query
/// runs. With the split, the query span has the SQL from the start, also when the
/// query fails before it runs, for example on a pool timeout. `sqlx-otel` does the
/// same in its `RebuiltQuery`.
struct SplitQuery<DB: Database> {
    sql: SqlStr,
    statement: Option<DB::Statement>,
    arguments: Result<Option<DB::Arguments>, BoxDynError>,
    persistent: bool,
}

impl<DB: Database> SplitQuery<DB> {
    fn new<'q, E: Execute<'q, DB>>(mut query: E) -> Self {
        // Read the parts in the same order as the sqlx drivers. `sql` takes the
        // query by value, so it comes last. A `query!` query is persistent only
        // while it still has its arguments, so `persistent` comes after them.
        let statement = query.statement().cloned();
        let arguments = query.take_arguments();
        let persistent = query.persistent();
        let sql = query.sql();

        Self {
            sql,
            statement,
            arguments,
            persistent,
        }
    }

    /// Returns the SQL without leading and trailing whitespace, for the name and
    /// the `db.query.text` of the query span. The `flareapp-tracing` layer names
    /// the spans of sqlx events after their SQL without whitespace too.
    fn text(&self) -> &str {
        self.sql.as_str().trim()
    }
}

impl<DB: Database> Execute<'_, DB> for SplitQuery<DB> {
    fn sql(self) -> SqlStr {
        self.sql
    }

    fn statement(&self) -> Option<&DB::Statement> {
        self.statement.as_ref()
    }

    fn take_arguments(&mut self) -> Result<Option<DB::Arguments>, BoxDynError> {
        mem::replace(&mut self.arguments, Ok(None))
    }

    fn persistent(&self) -> bool {
        self.persistent
    }
}

/// Runs `query` with `executor` and a new query span, for
/// `Executor::fetch_many`.
pub(crate) fn fetch_many<'e, 'q, 'c, DB, X, E>(
    database: &DatabaseAttributes,
    executor: X,
    query: E,
) -> QueryStream<'e, DB>
where
    DB: Database,
    X: Executor<'c, Database = DB>,
    'q: 'e,
    'c: 'e,
    E: 'q + Execute<'q, DB>,
{
    let query = SplitQuery::new(query);
    let span = query_span(database, query.text());
    let stream = executor.fetch_many(query);

    traced_stream::<DB>(span, stream)
}

/// Runs `query` with `executor` and a new query span, for
/// `Executor::fetch_optional`.
pub(crate) fn fetch_optional<'e, 'q, 'c, DB, X, E>(
    database: &DatabaseAttributes,
    executor: X,
    query: E,
) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
where
    DB: Database,
    X: Executor<'c, Database = DB>,
    'q: 'e,
    'c: 'e,
    E: 'q + Execute<'q, DB>,
{
    let query = SplitQuery::new(query);
    let span = query_span(database, query.text());
    let future = executor.fetch_optional(query);

    traced_row::<DB>(span, future)
}

/// Wraps the row stream of a query. The wrapper counts the rows, and records the
/// error on `span`. The span closes when the stream is dropped.
fn traced_stream<'e, DB: Database>(span: Span, stream: QueryStream<'e, DB>) -> QueryStream<'e, DB> {
    Box::pin(TracedStream::<'e, DB> {
        stream,
        span,
        rows: 0,
    })
}

struct TracedStream<'e, DB: Database> {
    stream: QueryStream<'e, DB>,
    span: Span,
    rows: u64,
}

impl<DB: Database> Stream for TracedStream<'_, DB> {
    type Item = Result<Either<DB::QueryResult, DB::Row>, sqlx::Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Every field is `Unpin`, so no pin projection is needed.
        let this = &mut *self;
        let item = ready!(this.stream.as_mut().poll_next(context));

        match &item {
            Some(Ok(Either::Right(_))) => this.rows += 1,
            Some(Err(error)) => record_error(&this.span, error),
            _ => {}
        }

        Poll::Ready(item)
    }
}

impl<DB: Database> Drop for TracedStream<'_, DB> {
    fn drop(&mut self) {
        self.span.record("db.response.returned_rows", self.rows);
    }
}

/// Wraps a query that returns at most one row. When the query ends, the wrapper
/// records the row count (0 or 1), or the error, on `span`. The span closes when
/// the query is done.
fn traced_row<DB: Database>(
    span: Span,
    future: BoxFuture<'_, Result<Option<DB::Row>, sqlx::Error>>,
) -> BoxFuture<'_, Result<Option<DB::Row>, sqlx::Error>> {
    Box::pin(async move {
        let result = future.await;
        match &result {
            Ok(row) => {
                span.record("db.response.returned_rows", u64::from(row.is_some()));
            }
            Err(error) => record_error(&span, error),
        }

        result
    })
}

/// Marks the span as failed, following OpenTelemetry: `error.type` is the
/// database's error code, like the SQLSTATE `23505`, or the class of the error.
///
/// The class is the variant name of the sqlx error, like `Database` or
/// `PoolTimedOut`. An error report of the same error gets the same class.
fn record_error(span: &Span, error: &sqlx::Error) {
    let class = erased_exception_class(error);
    let code = match error {
        sqlx::Error::Database(database_error) => database_error.code(),
        _ => None,
    };

    if let Some(code) = code.as_deref() {
        span.record("db.response.status_code", code);
    }
    span.record(
        "error.type",
        code.as_deref().or(class.as_deref()).unwrap_or("_OTHER"),
    );
    span.record_error(
        class.as_deref().unwrap_or("sqlx::Error"),
        &error.to_string(),
    );
}

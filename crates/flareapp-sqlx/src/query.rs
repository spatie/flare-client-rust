//! The `query` span of one query: created before sqlx runs the query, filled in
//! while it runs, and closed when its result is in.
//!
//! The span is never entered. The SQLite driver of sqlx gives a copy of the
//! current span to its worker thread, and a query span that the worker holds
//! closes late, on that thread. Without entering, the log event of sqlx comes in
//! the parent span, so the span tells the layer which SQL it runs.

use std::borrow::Cow;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_core::future::BoxFuture;
use futures_core::stream::{BoxStream, Stream};
use sqlx::error::BoxDynError;
use sqlx::{Database, Either, Execute, Executor, SqlStr};
use tracing::Span;
use tracing::field::Empty;

use flareapp_tracing::SpanExt;

use crate::database::DatabaseAttributes;

/// The rows and results that `Executor::fetch_many` returns.
pub(crate) type QueryStream<'e, DB> = BoxStream<
    'e,
    Result<Either<<DB as Database>::QueryResult, <DB as Database>::Row>, sqlx::Error>,
>;

/// Creates the span of a query that runs `sql`.
fn query_span(database: &DatabaseAttributes, sql: &str) -> Span {
    // Like Flare's PHP client, the span is named after its SQL. sqlx binds values
    // as parameters, so the SQL has no values in it.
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

/// A query taken apart before it runs, so its span has the SQL from the start,
/// also when the query fails before sqlx reads it, like on a pool timeout.
/// `sqlx-otel` does the same in its `RebuiltQuery`.
struct SplitQuery<DB: Database> {
    sql: SqlStr,
    statement: Option<DB::Statement>,
    /// `None` after sqlx took the arguments.
    arguments: Option<Result<Option<DB::Arguments>, BoxDynError>>,
    persistent: bool,
}

impl<DB: Database> SplitQuery<DB> {
    fn new<'q, E: Execute<'q, DB>>(mut query: E) -> Self {
        // The order of the sqlx drivers: `sql` takes the query, and a query of the
        // `query!` macro is only persistent while it still has its arguments.
        let statement = query.statement().cloned();
        let arguments = query.take_arguments();
        let persistent = query.persistent();
        let sql = query.sql();

        Self {
            sql,
            statement,
            arguments: Some(arguments),
            persistent,
        }
    }

    /// Returns the SQL without the spaces around it, like the layer reads it from
    /// the log event of sqlx.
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
        self.arguments.take().unwrap_or(Ok(None))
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

/// Counts the rows of a query and records its error. The span closes when the
/// stream is dropped.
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

/// Records the row or the error of a query that returns at most one row. The
/// span closes when the query is done.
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
/// database's error code, like the SQLSTATE `23505`, or the kind of error.
fn record_error(span: &Span, error: &sqlx::Error) {
    let kind = error_kind(error);
    let code = match error {
        sqlx::Error::Database(error) => error.code().map(Cow::into_owned),
        _ => None,
    };

    if let Some(code) = &code {
        span.record("db.response.status_code", code.as_str());
    }
    span.record(
        "error.type",
        code.as_deref().unwrap_or(kind.unwrap_or("_OTHER")),
    );
    let exception_type = match kind {
        Some(kind) => format!("sqlx::Error::{kind}"),
        None => "sqlx::Error".to_owned(),
    };
    span.record_error(&exception_type, &error.to_string());
}

/// Returns the name of the variant of a sqlx error, like `PoolTimedOut`. `None`
/// for a variant of a newer sqlx version.
fn error_kind(error: &sqlx::Error) -> Option<&'static str> {
    let kind = match error {
        sqlx::Error::Configuration(_) => "Configuration",
        sqlx::Error::InvalidArgument(_) => "InvalidArgument",
        sqlx::Error::Database(_) => "Database",
        sqlx::Error::Io(_) => "Io",
        sqlx::Error::Tls(_) => "Tls",
        sqlx::Error::Protocol(_) => "Protocol",
        sqlx::Error::RowNotFound => "RowNotFound",
        sqlx::Error::TypeNotFound { .. } => "TypeNotFound",
        sqlx::Error::ColumnIndexOutOfBounds { .. } => "ColumnIndexOutOfBounds",
        sqlx::Error::ColumnNotFound(_) => "ColumnNotFound",
        sqlx::Error::ColumnDecode { .. } => "ColumnDecode",
        sqlx::Error::Encode(_) => "Encode",
        sqlx::Error::Decode(_) => "Decode",
        sqlx::Error::AnyDriverError(_) => "AnyDriverError",
        sqlx::Error::PoolTimedOut => "PoolTimedOut",
        sqlx::Error::PoolClosed => "PoolClosed",
        sqlx::Error::WorkerCrashed => "WorkerCrashed",
        sqlx::Error::InvalidSavePointStatement => "InvalidSavePointStatement",
        sqlx::Error::BeginFailed => "BeginFailed",
        _ => return None,
    };
    Some(kind)
}

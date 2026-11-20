//! The `query` span of one query: created before sqlx runs the query, filled in
//! while it runs, and closed when its result is in.

use std::borrow::Cow;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_core::future::BoxFuture;
use futures_core::stream::{BoxStream, Stream};
use sqlx::error::BoxDynError;
use sqlx::{Database, Either, Execute, Executor, SqlStr};
use tracing::field::Empty;
use tracing::{Instrument, Span};

use flareapp_tracing::SpanExt;

use crate::database::DatabaseAttributes;

/// The rows and results that `Executor::fetch_many` returns.
pub(crate) type QueryStream<'e, DB> = BoxStream<
    'e,
    Result<Either<<DB as Database>::QueryResult, <DB as Database>::Row>, sqlx::Error>,
>;

/// Creates the span of a query. The SQL is added once sqlx reads it.
fn query_span(database: &DatabaseAttributes) -> Span {
    tracing::info_span!(
        "query",
        otel.name = Empty,
        otel.kind = "client",
        db.system.name = database.system,
        db.namespace = database.namespace.as_deref(),
        db.query.text = Empty,
        db.response.returned_rows = Empty,
        db.response.status_code = Empty,
        error.type = Empty,
        server.address = database.address.as_deref(),
        server.port = database.port,
    )
}

/// A query that writes its SQL on the span when sqlx reads it. sqlx takes the
/// SQL out of a query, so it can't be read before the query runs.
struct ReadSql<E> {
    query: E,
    span: Span,
}

impl<E> ReadSql<E> {
    fn new(query: E, span: &Span) -> Self {
        Self {
            query,
            span: span.clone(),
        }
    }
}

impl<'q, DB: Database, E: Execute<'q, DB>> Execute<'q, DB> for ReadSql<E> {
    fn sql(self) -> SqlStr {
        let sql = self.query.sql();
        // Like Flare's PHP client, the span is named after its SQL. sqlx binds
        // values as parameters, so the SQL has no values in it.
        let text = sql.as_str().trim();
        self.span.record("otel.name", text);
        self.span.record("db.query.text", text);
        sql
    }

    fn statement(&self) -> Option<&DB::Statement> {
        self.query.statement()
    }

    fn take_arguments(&mut self) -> Result<Option<DB::Arguments>, BoxDynError> {
        self.query.take_arguments()
    }

    fn persistent(&self) -> bool {
        self.query.persistent()
    }
}

/// Runs `query` with `executor` inside a new query span, for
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
    let span = query_span(database);
    let query = ReadSql::new(query, &span);
    let stream = span.in_scope(|| executor.fetch_many(query));
    traced_stream::<DB>(span, stream)
}

/// Runs `query` with `executor` inside a new query span, for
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
    let span = query_span(database);
    let query = ReadSql::new(query, &span);
    let future = span.in_scope(|| executor.fetch_optional(query));
    traced_row::<DB>(span, future)
}

/// Runs the rows of a query inside its span. The span counts the rows, records
/// an error, and closes when the stream is dropped.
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
        let _entered = this.span.enter();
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

/// Runs a query that returns at most one row inside its span.
fn traced_row<DB: Database>(
    span: Span,
    future: BoxFuture<'_, Result<Option<DB::Row>, sqlx::Error>>,
) -> BoxFuture<'_, Result<Option<DB::Row>, sqlx::Error>> {
    let recorder = span.clone();
    Box::pin(
        async move {
            let result = future.await;
            match &result {
                Ok(row) => {
                    recorder.record("db.response.returned_rows", u64::from(row.is_some()));
                }
                Err(error) => record_error(&recorder, error),
            }
            result
        }
        .instrument(span),
    )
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

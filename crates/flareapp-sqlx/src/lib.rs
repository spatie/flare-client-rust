//! Sends sqlx queries to Flare as `query` spans, with the database they run on
//! and the error when they fail.
//!
//! Wrap your sqlx pool in a [`Pool`], and run queries on the wrapper like on the
//! sqlx pool. Queries in transactions and on connections from the wrapper also
//! become `query` spans:
//!
//! ```no_run
//! # #[cfg(feature = "sqlite")]
//! # async fn example() -> Result<(), sqlx::Error> {
//! let pool = flareapp_sqlx::Pool::from(sqlx::SqlitePool::connect("sqlite://shop.db").await?);
//!
//! let users = sqlx::query("SELECT id FROM users").fetch_all(&pool).await?;
//!
//! let mut transaction = pool.begin().await?;
//! sqlx::query("UPDATE users SET name = $1 WHERE id = $2")
//!     .bind("Ada")
//!     .bind(7)
//!     .execute(&mut transaction)
//!     .await?;
//! transaction.commit().await?;
//! # Ok(())
//! # }
//! ```
//!
//! Turn on a feature for each database you use: `postgres`, `mysql` or `sqlite`.
//!
//! Each query span gets these attributes, with the names of OpenTelemetry:
//!
//! - `db.system.name`, like `postgresql`. Flare reads the SQL dialect from this
//!   attribute.
//! - `db.namespace`, the name of the database, and `server.address` and
//!   `server.port`, from the connect options of the pool. SQLite has none of these.
//! - `db.query.text`, the SQL, also used as the span name, and
//!   `db.response.returned_rows`.
//! - On an error: the status Error, `error.type`, `db.response.status_code` for
//!   errors of the database, and an `exception` event with the error message.
//!
//! The spans need the `flareapp-tracing` layer. Queries that do not run through
//! a [`Pool`], like queries on `&mut *transaction` of a plain sqlx transaction,
//! still become `query` spans from the log events of sqlx, without these
//! attributes. See the `flareapp-tracing` docs.

mod database;
mod query;

use std::fmt;
use std::sync::Arc;

use futures_core::future::BoxFuture;
use sqlx::{Database, Execute, Executor, SqlStr};

use crate::database::DatabaseAttributes;
pub use crate::database::TracedDatabase;
use crate::query::QueryStream;

/// A sqlx pool whose queries become `query` spans. Create the wrapper from a sqlx
/// pool with `Pool::from`.
///
/// A clone of the wrapper is cheap, because the clones share the same
/// connections, like clones of a sqlx pool.
pub struct Pool<DB: Database> {
    pool: sqlx::Pool<DB>,
    database: Arc<DatabaseAttributes>,
}

impl<DB: TracedDatabase> From<sqlx::Pool<DB>> for Pool<DB> {
    fn from(pool: sqlx::Pool<DB>) -> Self {
        let database = Arc::new(DB::attributes(&pool.connect_options()));

        Self { pool, database }
    }
}

impl<DB: Database> Pool<DB> {
    /// Takes a connection from the pool. Queries on the returned
    /// [`PoolConnection`] become `query` spans.
    ///
    /// # Errors
    ///
    /// Fails like `sqlx::Pool::acquire`, for example when no connection is free
    /// before the acquire timeout of the pool.
    pub async fn acquire(&self) -> Result<PoolConnection<DB>, sqlx::Error> {
        let connection = self.pool.acquire().await?;

        Ok(PoolConnection {
            connection,
            database: Arc::clone(&self.database),
        })
    }

    /// Starts a transaction on a connection from the pool. Queries in the
    /// transaction become `query` spans. Dropping the transaction without
    /// [`Transaction::commit`] rolls the transaction back.
    ///
    /// # Errors
    ///
    /// Fails like `sqlx::Pool::begin`: when no connection is free, or the
    /// database refuses to start the transaction.
    pub async fn begin(&self) -> Result<Transaction<DB>, sqlx::Error> {
        let transaction = self.pool.begin().await?;

        Ok(Transaction {
            transaction,
            database: Arc::clone(&self.database),
        })
    }

    /// Returns the wrapped sqlx pool. Use the sqlx pool for what the wrapper does
    /// not offer, like migrations or closing the pool.
    ///
    /// Queries on the sqlx pool get a `query` span only from the sqlx event, without
    /// the database attributes of this crate.
    pub fn inner(&self) -> &sqlx::Pool<DB> {
        &self.pool
    }
}

// `derive(Clone)` adds a `DB: Clone` bound, which the pool does not need.
impl<DB: Database> Clone for Pool<DB> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            database: Arc::clone(&self.database),
        }
    }
}

impl<DB: Database> fmt::Debug for Pool<DB> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Pool")
            .field("pool", &self.pool)
            .field("database", &self.database)
            .finish()
    }
}

impl<'p, DB> Executor<'p> for &'p Pool<DB>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    type Database = DB;

    fn fetch_many<'e, 'q, E>(self, query: E) -> QueryStream<'e, DB>
    where
        'q: 'e,
        'p: 'e,
        E: 'q + Execute<'q, DB>,
    {
        query::fetch_many(&self.database, &self.pool, query)
    }

    fn fetch_optional<'e, 'q, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
    where
        'q: 'e,
        'p: 'e,
        E: 'q + Execute<'q, DB>,
    {
        query::fetch_optional(&self.database, &self.pool, query)
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [DB::TypeInfo],
    ) -> BoxFuture<'e, Result<DB::Statement, sqlx::Error>>
    where
        'p: 'e,
    {
        self.pool.prepare_with(sql, parameters)
    }
}

/// A connection from a [`Pool`]. Queries on this connection become `query` spans.
/// Dropping the connection returns it to the pool.
pub struct PoolConnection<DB: Database> {
    connection: sqlx::pool::PoolConnection<DB>,
    database: Arc<DatabaseAttributes>,
}

impl<DB: Database> fmt::Debug for PoolConnection<DB> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PoolConnection")
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

impl<'c, DB> Executor<'c> for &'c mut PoolConnection<DB>
where
    DB: Database,
    for<'a> &'a mut DB::Connection: Executor<'a, Database = DB>,
{
    type Database = DB;

    fn fetch_many<'e, 'q, E>(self, query: E) -> QueryStream<'e, DB>
    where
        'q: 'e,
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        query::fetch_many(&self.database, &mut *self.connection, query)
    }

    fn fetch_optional<'e, 'q, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
    where
        'q: 'e,
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        query::fetch_optional(&self.database, &mut *self.connection, query)
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [DB::TypeInfo],
    ) -> BoxFuture<'e, Result<DB::Statement, sqlx::Error>>
    where
        'c: 'e,
    {
        (&mut *self.connection).prepare_with(sql, parameters)
    }
}

/// A transaction from [`Pool::begin`]. Queries in the transaction become `query`
/// spans. Dropping the transaction without [`Transaction::commit`] rolls the
/// transaction back.
pub struct Transaction<DB: Database> {
    transaction: sqlx::Transaction<'static, DB>,
    database: Arc<DatabaseAttributes>,
}

impl<DB: Database> Transaction<DB> {
    /// Commits the transaction.
    ///
    /// # Errors
    ///
    /// Fails like `sqlx::Transaction::commit`, for example when the connection
    /// to the database is lost.
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        self.transaction.commit().await
    }

    /// Rolls the transaction back.
    ///
    /// # Errors
    ///
    /// Fails like `sqlx::Transaction::rollback`, for example when the connection
    /// to the database is lost.
    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        self.transaction.rollback().await
    }
}

impl<DB: Database> fmt::Debug for Transaction<DB> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Transaction")
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

impl<'c, DB> Executor<'c> for &'c mut Transaction<DB>
where
    DB: Database,
    for<'a> &'a mut DB::Connection: Executor<'a, Database = DB>,
{
    type Database = DB;

    fn fetch_many<'e, 'q, E>(self, query: E) -> QueryStream<'e, DB>
    where
        'q: 'e,
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        query::fetch_many(&self.database, &mut *self.transaction, query)
    }

    fn fetch_optional<'e, 'q, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
    where
        'q: 'e,
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        query::fetch_optional(&self.database, &mut *self.transaction, query)
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [DB::TypeInfo],
    ) -> BoxFuture<'e, Result<DB::Statement, sqlx::Error>>
    where
        'c: 'e,
    {
        (&mut *self.transaction).prepare_with(sql, parameters)
    }
}

#[cfg(test)]
mod tests;

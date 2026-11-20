//! What a query span says about its database: the type, the name and the server.
//! Each sqlx driver keeps these in its own connect options, so each supported
//! driver has its own implementation of [`TracedDatabase`].

use sqlx::{Connection, Database};

/// The database that a pool connects to, as OpenTelemetry attributes.
///
/// Public only because the sealed trait returns it: code outside this crate
/// can't name it.
#[derive(Debug)]
pub struct DatabaseAttributes {
    /// `db.system.name`, like `postgresql`.
    pub(crate) system: &'static str,
    /// `db.namespace`: the name of the database, when the connect options have one.
    pub(crate) namespace: Option<String>,
    /// `server.address`: the host name, or the path of a Unix socket.
    pub(crate) address: Option<String>,
    /// `server.port`, when the connection uses TCP.
    pub(crate) port: Option<u16>,
}

impl DatabaseAttributes {
    /// Creates the attributes of a database without a server, like SQLite.
    #[cfg_attr(
        not(feature = "sqlite"),
        expect(dead_code, reason = "only SQLite has no server")
    )]
    fn local(system: &'static str) -> Self {
        Self {
            system,
            namespace: None,
            address: None,
            port: None,
        }
    }

    /// Creates the attributes of a database server. A connection over a Unix
    /// socket has the path of the socket as its address, and no port.
    #[cfg(any(feature = "postgres", feature = "mysql"))]
    fn server(
        system: &'static str,
        database: Option<&str>,
        socket: Option<&std::path::PathBuf>,
        host: &str,
        port: u16,
    ) -> Self {
        let (address, port) = match socket {
            Some(socket) => (socket.display().to_string(), None),
            None => (host.to_owned(), Some(port)),
        };

        Self {
            system,
            namespace: database.map(str::to_owned),
            address: Some(address),
            port,
        }
    }
}

pub(crate) mod sealed {
    use super::{Connection, Database, DatabaseAttributes};

    /// Reads the attributes of a database from its connect options. Sealed, so
    /// only this crate decides which databases are supported.
    pub trait Sealed: Database {
        /// Returns the attributes of the database that `options` connect to.
        fn attributes(options: &<Self::Connection as Connection>::Options) -> DatabaseAttributes;
    }
}

/// A sqlx database that Flare can describe on its query spans: PostgreSQL,
/// MySQL or SQLite. Turn on the `postgres`, `mysql` or `sqlite` feature for each
/// database you use.
pub trait TracedDatabase: sealed::Sealed {}

impl<DB: sealed::Sealed> TracedDatabase for DB {}

#[cfg(feature = "postgres")]
impl sealed::Sealed for sqlx_postgres::Postgres {
    fn attributes(options: &sqlx_postgres::PgConnectOptions) -> DatabaseAttributes {
        DatabaseAttributes::server(
            "postgresql",
            options.get_database(),
            options.get_socket(),
            options.get_host(),
            options.get_port(),
        )
    }
}

#[cfg(feature = "mysql")]
impl sealed::Sealed for sqlx_mysql::MySql {
    fn attributes(options: &sqlx_mysql::MySqlConnectOptions) -> DatabaseAttributes {
        DatabaseAttributes::server(
            "mysql",
            options.get_database(),
            options.get_socket(),
            options.get_host(),
            options.get_port(),
        )
    }
}

// SQLite has no server, and its file name is no name of the database.
#[cfg(feature = "sqlite")]
impl sealed::Sealed for sqlx_sqlite::Sqlite {
    fn attributes(_options: &sqlx_sqlite::SqliteConnectOptions) -> DatabaseAttributes {
        DatabaseAttributes::local("sqlite")
    }
}

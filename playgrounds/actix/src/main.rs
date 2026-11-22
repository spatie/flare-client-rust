//! A small actix-web app with sqlx to try the Flare client by hand.
//!
//! Each route tries one feature of the Flare client.

use std::error::Error;
use std::fmt;

use actix_web::{App, HttpResponse, HttpServer, ResponseError, web};
use serde_json::json;
use sqlx::Sqlite;
use sqlx::sqlite::SqlitePoolOptions;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

use flareapp::User;
use flareapp::sqlx::Pool;

/// Loads `playgrounds/actix/.env` before the Flare client reads its `FLARE_*`
/// variables.
fn flare_config() -> flareapp::Config {
    // `.env` is optional, because the variables can also come from the shell.
    let _ = dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/.env"));

    flareapp::config!()
}

#[flareapp::main(
    config = flare_config,
    environment = "local",
    traces_sample_rate = 1.0,
    debug = true
)]
#[actix_web::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // The filter is on the log output only, so the DEBUG query events of sqlx
    // still reach Flare and become query spans.
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(LevelFilter::INFO))
        .with(flareapp::tracing::layer().send_logs(tracing::Level::INFO))
        .init();

    let database = web::Data::new(database().await?);
    tracing::info!("listening on http://127.0.0.1:3001");

    HttpServer::new(move || {
        App::new()
            .wrap(flareapp::actix::middleware())
            .app_data(database.clone())
            .route("/", web::get().to(|| async { "ok" }))
            .route("/users/{id}", web::get().to(show_user))
            .route("/query-error", web::get().to(query_error))
            .route("/error", web::get().to(error))
            .route("/panic", web::get().to(panic))
    })
    .bind(("127.0.0.1", 3001))?
    .run()
    .await?;

    // When `main` ends, `#[flareapp::main]` sends queued data before the process exits.
    Ok(())
}

/// Creates an in-memory SQLite database with two users. The pool has one
/// connection, because each SQLite connection to `:memory:` opens its own empty
/// database. The Flare pool adds the database and failed queries to the query
/// spans.
async fn database() -> Result<Pool<Sqlite>, sqlx::Error> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;

    sqlx::query("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, email TEXT)")
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO users VALUES (1, 'Ada Lovelace', 'ada@example.com'), \
         (2, 'Grace Hopper', 'grace@example.com')",
    )
    .execute(&pool)
    .await?;

    Ok(Pool::from(pool))
}

/// An error of this app. actix turns this error into a 500 response, and the
/// middleware reports the error.
#[derive(Debug)]
struct PaymentFailed {
    order_id: u32,
}

impl fmt::Display for PaymentFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "payment for order {} failed", self.order_id)
    }
}

impl ResponseError for PaymentFailed {}

/// Loads a user with two queries, which show up as query spans in the trace.
/// The report of an unknown user shows the route `GET /users/{id}`.
async fn show_user(
    id: web::Path<i64>,
    database: web::Data<Pool<Sqlite>>,
) -> Result<HttpResponse, actix_web::Error> {
    let id = id.into_inner();
    let (user, count) = load_user(database.get_ref(), id)
        .await
        .map_err(actix_web::error::ErrorInternalServerError)?;

    let Some((name, email)) = user else {
        flareapp::report_message(format!("Unknown user {id}"), flareapp::Level::Warning);
        return Ok(HttpResponse::NotFound().body("unknown user"));
    };

    flareapp::configure_scope(|scope| {
        scope.set_user(User::new(id.to_string()).email(email).name(name.clone()));
        scope.set_context("users", json!({ "count": count }));
    });

    Ok(HttpResponse::Ok().body(format!("{name}, one of {count} users")))
}

/// Loads one user and counts all users, with one query each.
async fn load_user(
    database: &Pool<Sqlite>,
    id: i64,
) -> Result<(Option<(String, String)>, i64), sqlx::Error> {
    let user = sqlx::query_as("SELECT name, email FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(database)
        .await?;
    let (count,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(database)
        .await?;

    Ok((user, count))
}

/// Returns an error. The error becomes a 500 response, so the middleware reports
/// the error.
async fn error() -> Result<HttpResponse, PaymentFailed> {
    Err(PaymentFailed { order_id: 7 })
}

/// Panics inside a handler.
#[expect(clippy::panic, reason = "this route exists to test panic reporting")]
async fn panic() -> &'static str {
    let orders: Vec<u32> = Vec::new();
    let first = orders
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no orders to ship"));
    tracing::info!("shipping order {first}");

    "unreachable"
}

/// Runs a query on a table that does not exist, so the query span is marked as
/// failed. The handler still answers with 200, so the middleware sends no error
/// report. The failure shows on the query span.
async fn query_error(database: web::Data<Pool<Sqlite>>) -> HttpResponse {
    match sqlx::query("SELECT * FROM orders")
        .fetch_all(database.get_ref())
        .await
    {
        Ok(_) => HttpResponse::Ok().body("the query worked"),
        Err(error) => HttpResponse::Ok().body(format!("the query failed: {error}")),
    }
}

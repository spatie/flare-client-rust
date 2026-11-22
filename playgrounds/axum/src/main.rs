//! A small axum app to try the Flare client by hand.
//!
//! Each route tries one feature of the Flare client.

use std::error::Error;
use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::{Path, State};
use axum::routing::get;
use reqwest_middleware::ClientWithMiddleware;
use serde_json::json;
use sqlx::Sqlite;
use sqlx::sqlite::SqlitePoolOptions;
use tracing::Instrument;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

use flareapp::sqlx::Pool;
use flareapp::{Level, User};

/// Loads `playgrounds/axum/.env` before the Flare client reads its `FLARE_*`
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
#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(LevelFilter::INFO))
        .with(
            flareapp::tracing::layer()
                .send_logs(tracing::Level::INFO)
                .report_errors(true),
        )
        .init();

    let state = AppState {
        http: traced_client(),
        database: database().await?,
    };

    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route("/error", get(error))
        .route("/panic", get(panic))
        .route("/message", get(message))
        .route("/log", get(log))
        .route("/slow", get(slow))
        .route("/users/{id}", get(show_user))
        .route("/outgoing", get(outgoing))
        .route("/anyhow", get(anyhow_error))
        .layer(flareapp::tower::layer())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    tracing::info!("listening on http://127.0.0.1:3000");

    // `into_make_service_with_connect_info` puts the client address in each
    // request. The Flare middleware sends that address as `client.address`.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;

    // When `main` ends, `#[flareapp::main]` sends queued data before the process exits.
    Ok(())
}

/// The state that all handlers share: an HTTP client for outgoing calls and the
/// database.
#[derive(Clone)]
struct AppState {
    http: ClientWithMiddleware,
    database: Pool<Sqlite>,
}

/// Creates an in-memory SQLite database with two users. The pool has one
/// connection, because each SQLite connection to `:memory:` opens its own empty
/// database.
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

/// An error type of this app, to show how the Flare client names exception
/// classes.
#[derive(Debug)]
struct PaymentFailed {
    order_id: u32,
}

impl fmt::Display for PaymentFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "payment for order {} failed", self.order_id)
    }
}

impl Error for PaymentFailed {}

/// Reports a handled error with extra context.
async fn error() -> String {
    flareapp::glow("checkout started", Level::Info, json!({ "order_id": 7 }));

    let error = PaymentFailed { order_id: 7 };
    let id = flareapp::report_error_with(&error, |report| {
        report.set_context("payment", json!({ "provider": "mollie" }));
    });

    format!("reported {error}, id: {}", display_id(id))
}

/// Panics inside a handler. Tokio catches the panic, so the server keeps running.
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

/// Reports a message with a glow before it.
async fn message() -> String {
    flareapp::glow("stock checked", Level::Debug, json!({ "sku": "TSHIRT-M" }));
    let id = flareapp::report_message("Stock for TSHIRT-M is low", Level::Warning);

    format!("reported a message, id: {}", display_id(id))
}

/// Writes logs at every level. INFO and above are sent as logs and kept as
/// breadcrumbs, and the `error!` line also becomes an error report.
async fn log() -> &'static str {
    tracing::trace!("looking up the cart");
    tracing::debug!(items = 3, "cart loaded");
    tracing::info!(order_id = 7, total = 49.95, "order placed");
    tracing::warn!(order_id = 7, attempt = 2, "payment provider is slow");
    tracing::error!(order_id = 7, provider = "mollie", "payment failed");

    "wrote logs at every level"
}

/// Runs nested spans with short sleeps, so the trace shows a small tree.
#[tracing::instrument]
async fn slow() -> &'static str {
    let order = load_order(7).await;
    save_order(order).await;

    "done"
}

#[tracing::instrument]
async fn load_order(order_id: u32) -> u32 {
    tokio::time::sleep(Duration::from_millis(30)).await;

    order_id
}

#[tracing::instrument]
async fn save_order(order_id: u32) {
    let query = tracing::info_span!(
        "Query - update orders",
        db.statement = "update orders set paid = 1 where id = ?",
    );
    tokio::time::sleep(Duration::from_millis(20))
        .instrument(query)
        .await;
    tracing::info!(order_id, "order saved");
}

/// Loads the user from the database, sets the user and context for this request
/// only, then reports an error. The queries show up as query spans in the trace,
/// and the report shows the route `GET /users/{id}` as its entry point. An unknown
/// user is reported as a message.
async fn show_user(Path(id): Path<i64>, State(state): State<AppState>) -> String {
    let (user, count) = match load_user(&state.database, id).await {
        Ok(found) => found,
        Err(error) => {
            let report = flareapp::report_error(&error);
            return format!("query failed: {error}, id: {}", display_id(report));
        }
    };

    let Some((name, email)) = user else {
        let report = flareapp::report_message(format!("Unknown user {id}"), Level::Warning);
        return format!("unknown user, id: {}", display_id(report));
    };

    flareapp::configure_scope(|scope| {
        scope.set_user(User::new(id.to_string()).email(email).name(name));
        scope.set_context("users", json!({ "count": count }));
    });

    let error = PaymentFailed { order_id: 7 };
    let report = flareapp::report_error(&error);

    format!("reported {error}, id: {}", display_id(report))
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

/// Creates a reqwest client that continues the trace in outgoing calls. Create
/// the client only once, because the client keeps a pool of connections.
fn traced_client() -> ClientWithMiddleware {
    reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
        .with(flareapp::reqwest::TracePropagation)
        .build()
}

/// Calls `/slow` on this app through reqwest. Both requests end up in one trace.
async fn outgoing(State(state): State<AppState>) -> String {
    match state.http.get("http://127.0.0.1:3000/slow").send().await {
        Ok(response) => format!("called /slow: {}", response.status()),
        Err(error) => format!("call failed: {error}"),
    }
}

/// Reports an `anyhow` error with context.
async fn anyhow_error() -> String {
    let result = std::fs::read_to_string("/does/not/exist.toml").context("loading config");

    match result {
        Ok(_) => "loaded".to_owned(),
        Err(error) => {
            let id = flareapp::anyhow::report(&error);
            format!("reported {error:#}, id: {}", display_id(id))
        }
    }
}

fn display_id(id: Option<flareapp::ReportId>) -> String {
    id.map_or_else(
        || "none (Flare is disabled)".to_owned(),
        |id| id.to_string(),
    )
}

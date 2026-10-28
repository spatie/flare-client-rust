//! A small axum app to try the Flare client by hand.
//!
//! Each route triggers one SDK feature. Routes are added as the SDK grows.

use std::env;
use std::error::Error;
use std::fmt;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use flareapp::{Level, User};
use serde_json::json;
use tracing::Instrument;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // `.env` is optional: the variables may also come from the shell.
    let _ = dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/.env"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(LevelFilter::INFO))
        .with(
            flareapp::tracing::layer()
                .send_logs(tracing::Level::INFO)
                .report_errors(true),
        )
        .init();

    let mut config = flareapp::config!()
        .environment("local")
        .traces_sample_rate(1.0)
        .debug(true);
    if let Ok(endpoint) = env::var("FLARE_ENDPOINT") {
        config = config.endpoint(endpoint);
    }

    let flare = flareapp::init(config);
    if !flare.is_enabled() {
        tracing::warn!("FLARE_KEY is not set, Flare is disabled");
    }

    flareapp::configure_scope(|scope| {
        scope.set_user(
            User::new("42")
                .email("ada@example.com")
                .name("Ada Lovelace"),
        );
    });

    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route("/error", get(error))
        .route("/panic", get(panic))
        .route("/message", get(message))
        .route("/log", get(log))
        .route("/slow", get(slow));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    tracing::info!("listening on http://127.0.0.1:3000");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;

    // `flare` is dropped here, which sends queued data before the process exits.
    Ok(())
}

/// An error type of this app, to show how Flare names exception classes.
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

fn display_id(id: Option<flareapp::ReportId>) -> String {
    id.map_or_else(
        || "none (Flare is disabled)".to_owned(),
        |id| id.to_string(),
    )
}

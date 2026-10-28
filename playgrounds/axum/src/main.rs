//! A small axum app to try the Flare client by hand.
//!
//! Each route triggers one SDK feature. Routes are added as the SDK grows.

use std::env;
use std::error::Error;

use axum::Router;
use axum::routing::get;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // `.env` is optional: the variables may also come from the shell.
    let _ = dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/.env"));
    tracing_subscriber::fmt::init();

    let mut config = flareapp::config!().environment("local").debug(true);
    if let Ok(endpoint) = env::var("FLARE_ENDPOINT") {
        config = config.endpoint(endpoint);
    }

    let flare = flareapp::init(config);
    if !flare.is_enabled() {
        tracing::warn!("FLARE_KEY is not set, Flare is disabled");
    }

    let app = Router::new().route("/", get(|| async { "ok" }));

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

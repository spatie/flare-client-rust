//! The web routes, which run in the `web` middleware group. Each route tries one
//! feature of the Flare client.

use laravel::routing::Router;

/// Registers the web routes.
pub fn routes(route: &mut Router) {
    route.get("/", async || "The Flare playground for Laravel for Rust");
    // A failed request: an error with a `500` status.
    route.get("/error", async || {
        Err::<String, _>(laravel::Error::msg("the refund gateway timed out"))
    });
    // An error that the app reports itself, and handles.
    route.get("/report", async || {
        laravel::report(std::io::Error::other("the disk is full"));

        "Reported an error, and carried on"
    });
    route.get("/panic", panicking);
    route.get("/log", async || {
        tracing::info!(user = 42, "the user logged in");
        tracing::warn!("the cache is almost full");

        "Logged two lines"
    });
}

#[expect(clippy::panic, reason = "the route tries a panic")]
async fn panicking() -> &'static str {
    panic!("the card reader broke")
}

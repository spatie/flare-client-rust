//! The handlers that try one feature of the Flare client each: an error, a reported
//! error, a panic and logs.

use laravel::Error;

/// Fails the request with an error, which gives a `500` status.
pub async fn error() -> Result<String, Error> {
    Err(Error::msg("the refund gateway timed out"))
}

/// Reports an error that the app handles itself.
pub async fn report() -> &'static str {
    laravel::report(std::io::Error::other("the disk is full"));

    "Reported an error, and carried on"
}

/// Writes two log lines.
pub async fn log() -> &'static str {
    tracing::info!(user = 42, "the user logged in");
    tracing::warn!("the cache is almost full");

    "Logged two lines"
}

/// Panics, so the request fails.
#[expect(clippy::panic, reason = "the route tries a panic")]
pub async fn panic() -> &'static str {
    panic!("the card reader broke")
}

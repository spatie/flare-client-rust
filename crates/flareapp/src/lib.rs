//! Sends errors, logs and traces from Rust applications to [Flare](https://flareapp.io).
//!
//! # Getting started
//!
//! ```no_run
//! // Reads the API key from the `FLARE_KEY` environment variable.
//! let _flare = flareapp::init(flareapp::config!().environment("production"));
//!
//! // Your application runs here. When `_flare` is dropped, queued data is sent
//! // before the process exits.
//! ```
//!
//! Keep the guard in a named variable like `_flare`. `let _ = flareapp::init(…)`
//! drops the guard right away and stops Flare.
//!
//! # How data is sent
//!
//! Logs and traces are sent as OTLP/JSON, the standard format of OpenTelemetry. A
//! background thread collects them and sends them in batches, so your code never
//! waits for the network. When a request fails, it is tried again a few times, with
//! a longer wait before each new try.
//!
//! # Features
//!
//! - `ureq` (default): sends data with the `ureq` HTTP client. Without it, pass your
//!   own [`Transport`] to [`Config::transport`].

#[cfg(feature = "ureq")]
mod ureq;

pub use flareapp_core::{
    Config, Guard, Request, Response, Signal, Transport, TransportError, flush,
};

/// Starts Flare and returns a guard that keeps it running.
///
/// Without an API key, Flare stays disabled. All functions still work, but they
/// do nothing.
///
/// Keep the guard until your program ends. When the guard is dropped, it sends
/// the queued data and stops Flare:
///
/// ```no_run
/// let _flare = flareapp::init(flareapp::config!());
/// ```
///
/// Don't write `let _ = flareapp::init(…)`: that drops the guard right away and
/// stops Flare.
pub fn init(config: Config) -> Guard {
    #[cfg(feature = "ureq")]
    let config = config.default_transport(ureq::UreqTransport::new);

    flareapp_core::init(config)
}

/// Creates a [`Config`] that already has the name and version of your crate.
///
/// The name and version come from the `Cargo.toml` of the crate that calls this
/// macro, not from the Flare library.
///
/// ```
/// let config = flareapp::config!().environment("production");
/// ```
#[macro_export]
macro_rules! config {
    () => {
        $crate::Config::new()
            .service_name(::core::env!("CARGO_PKG_NAME"))
            .service_version(::core::env!("CARGO_PKG_VERSION"))
    };
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use flareapp_core::Client;
    use flareapp_otlp::{LogRecord, Severity};

    use super::*;

    #[test]
    #[cfg(feature = "ureq")]
    #[ignore = "sends a real log to Flare; needs FLARE_KEY"]
    fn sends_a_log_to_flare() {
        let config = Config::new()
            .debug(true)
            .default_transport(ureq::UreqTransport::new);
        let client = Client::start(config).expect("set FLARE_KEY");

        client.send_log(LogRecord::new(
            Severity::Info,
            "Hello from the flareapp Rust client test suite".to_owned(),
        ));

        assert!(client.flush(Duration::from_secs(15)));
    }
}

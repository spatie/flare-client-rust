//! Sends errors, logs and traces from Rust applications to [Flare](https://flareapp.io).
//!
//! # Getting started
//!
//! ```no_run
//! // Reads the API key from the `FLARE_KEY` environment variable or `.env` file.
//! let _flare = flareapp::init(flareapp::config!().environment("production"));
//!
//! // Your application runs here. When `_flare` is dropped, queued data is sent
//! // before the process exits.
//! ```
//!
//! Or let `#[flareapp::main]` do it, which also reports an error that `main`
//! returns:
//!
//! ```no_run
//! #[flareapp::main(environment = "production")]
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     // Your application runs here.
//!     Ok(())
//! }
//! ```
//!
//! # Reporting errors
//!
//! ```no_run
//! use flareapp::{Level, User};
//! use serde_json::json;
//!
//! flareapp::configure_scope(|scope| scope.set_user(User::new("42").email("a@b.c")));
//! flareapp::glow("cart updated", Level::Info, json!({ "items": 3 }));
//!
//! if let Err(error) = std::fs::read_to_string("orders.csv") {
//!     flareapp::report_error(&error);
//! }
//!
//! flareapp::report_message("Stock low", Level::Warning);
//! ```
//!
//! Panics are reported too, when the `panic` feature is on.
//!
//! Keep the guard in a named variable like `_flare`. `let _ = flareapp::init(…)`
//! drops the guard right away and stops Flare.
//!
//! # How data is sent
//!
//! Logs and traces are sent as OTLP, the standard format of OpenTelemetry, encoded
//! as protobuf. [`Config::otlp_protocol`] switches to OTLP/JSON. A background
//! thread collects them and sends them in batches, so your code never waits for the
//! network. When a request fails, the thread tries it again up to 3 times, and waits
//! longer before each new try.
//!
//! # Features
//!
//! - `ureq` (default): sends data with the `ureq` HTTP client. Without it, pass your
//!   own [`Transport`] to [`Config::transport`].
//! - `backtrace` (default): adds stack traces to reports. Without it, a report only
//!   has the line where it was made.
//! - `panic` (default): reports panics. Turns on `backtrace`.
//! - `macros` (default): the `#[flareapp::main]` attribute.
//! - `dotenv` (default): reads the settings of [`Config::new`] from the `.env`
//!   file, when the environment doesn't set them.
//! - `tracing`: sends `tracing` spans as traces, and events as logs and
//!   breadcrumbs. sqlx queries become query spans. See the `flareapp::tracing`
//!   module.
//! - `log`: sends `log` records as logs and breadcrumbs, see the `flareapp::log` module. Only needed
//!   when your app doesn't use `tracing`.
//! - `tower`: middleware that gives each request its own scope and root span. See
//!   the `flareapp::tower` module.
//! - `axum`: `tower`, plus the route name (`GET /users/{id}`) for axum apps. Axum
//!   itself is detected without this feature.
//! - `actix`: actix-web middleware that gives each request its own scope and root
//!   span, and reports server errors. See the `flareapp::actix` module. Turns on
//!   `backtrace`.
//! - `reqwest`: continues traces in outgoing reqwest calls. See the
//!   `flareapp::reqwest` module.
//! - `sqlx-postgres`, `sqlx-mysql`, `sqlx-sqlite`: a sqlx pool whose query spans
//!   name the database and show failed queries. See the `flareapp::sqlx` module.
//! - `anyhow`: reports `anyhow::Error`. See the `flareapp::anyhow` module. Turns on
//!   `backtrace`.

mod main_error;
#[cfg(feature = "ureq")]
mod ureq;

/// Helpers for `#[flareapp::main]`. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::main_error::{MainError, ReportMainError};
    pub use flareapp_core::workspace_root;

    /// Returns the first value that is set and not blank, or an empty string.
    pub fn first_set(values: &[Option<&'static str>]) -> &'static str {
        values
            .iter()
            .flatten()
            .map(|value| value.trim())
            .find(|value| !value.is_empty())
            .unwrap_or("")
    }
}

#[cfg(feature = "macros")]
pub use flareapp_macros::main;

/// Sends `tracing` spans and events to Flare. See the `flareapp-tracing` crate.
#[cfg(feature = "tracing")]
pub mod tracing {
    pub use flareapp_tracing::{FlareLayer, SpanExt, current_traceparent, layer};
}

/// Sends `log` records to Flare. See the `flareapp-log` crate.
#[cfg(feature = "log")]
pub mod log {
    pub use flareapp_log::Logger;
}

/// Tower middleware for Flare. See the `flareapp-tower` crate.
#[cfg(feature = "tower")]
pub mod tower {
    pub use flareapp_tower::{RequestLayer, RequestService, ResponseFuture, layer};
}

/// actix-web middleware for Flare. See the `flareapp-actix` crate.
#[cfg(feature = "actix")]
pub mod actix {
    pub use flareapp_actix::{Middleware, MiddlewareService, ResponseFuture, middleware};
}

/// Continues traces in outgoing reqwest calls. See the `flareapp-reqwest` crate.
#[cfg(feature = "reqwest")]
pub mod reqwest {
    pub use flareapp_reqwest::TracePropagation;
}

/// Sends sqlx queries as query spans, with the database and the errors. See the
/// `flareapp-sqlx` crate.
#[cfg(any(
    feature = "sqlx-postgres",
    feature = "sqlx-mysql",
    feature = "sqlx-sqlite"
))]
pub mod sqlx {
    pub use flareapp_sqlx::{Pool, PoolConnection, TracedDatabase, Transaction};
}

/// Reports `anyhow` errors. See the `flareapp-anyhow` crate.
#[cfg(feature = "anyhow")]
pub mod anyhow {
    pub use flareapp_anyhow::{report, report_with};
}

use std::error::Error;
use std::panic::Location;

pub use flareapp_core::{
    Config, EntryPoint, Guard, Level, OtlpProtocol, Report, ReportId, Request, Response, Scope,
    ScopeFutureExt, Signal, Transport, TransportError, User, WithScope, configure_scope, flush,
    glow, with_scope,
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

    let guard = flareapp_core::init(config);

    #[cfg(feature = "panic")]
    flareapp_panic::install();

    guard
}

/// Reports an error that your code handled.
///
/// The exception class is the Rust type of the error, and the message is its
/// `Display` output. Returns the tracking id of the report, or `None` when Flare is
/// disabled or `before_send` dropped the report.
#[track_caller]
pub fn report_error<E: Error + ?Sized>(error: &E) -> Option<ReportId> {
    report_error_with(error, |_| {})
}

/// Reports an error, and lets you change the report before it is sent.
///
/// ```no_run
/// # let error = std::io::Error::other("timeout");
/// flareapp::report_error_with(&error, |report| {
///     report.set_context("payment", serde_json::json!({ "provider": "mollie" }));
/// });
/// ```
#[track_caller]
pub fn report_error_with<E, F>(error: &E, configure: F) -> Option<ReportId>
where
    E: Error + ?Sized,
    F: FnOnce(&mut Report),
{
    report_with_frames(|location| Report::from_error(error, location), configure)
}

/// Reports a message, like a log line that needs attention.
///
/// Returns the tracking id of the report, or `None` when Flare is disabled or
/// `before_send` dropped the report.
#[track_caller]
pub fn report_message<M: Into<String>>(message: M, level: Level) -> Option<ReportId> {
    report_with_frames(
        |location| Report::from_message(message, level, location),
        |_| {},
    )
}

/// Builds a report, adds its stack trace, lets `configure` change it, and sends it.
///
/// Every function that sends a report goes through here. `make_report` only runs
/// when Flare is enabled, and gets the place where the public function was called.
#[track_caller]
fn report_with_frames<M, C>(make_report: M, configure: C) -> Option<ReportId>
where
    M: FnOnce(&'static Location<'static>) -> Report,
    C: FnOnce(&mut Report),
{
    let client = flareapp_core::current()?;
    let location = Location::caller();
    let mut report = make_report(location);

    #[cfg(feature = "backtrace")]
    report.set_frames(flareapp_backtrace::capture(&client));

    configure(&mut report);

    client.send_report(report)
}

/// Creates a [`Config`] that already has the name and version of your crate.
///
/// The name and version come from the `Cargo.toml` of the crate that calls this
/// macro, not from the Flare library. It also marks your crate's frames as
/// application code, sets the application path to the folder of your
/// `Cargo.toml`, and finds the root of your Cargo workspace.
///
/// It also reads the git commit while your app compiles, from the first of these
/// variables that is set: `FLARE_GIT_HASH`, `GITHUB_SHA` (GitHub Actions),
/// `CI_COMMIT_SHA` (GitLab), `CIRCLE_SHA1` (`CircleCI`) or `BITBUCKET_COMMIT`
/// (Bitbucket). A Docker build doesn't see these variables, so pass the commit
/// with `--build-arg` and an `ARG FLARE_GIT_HASH` line in the `Dockerfile`.
/// Without a commit, Flare reads it with `git` when the app starts, when the
/// folder of your `Cargo.toml` exists on that machine.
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
            .app_crate(::core::env!("CARGO_CRATE_NAME"))
            .application_path(::core::env!("CARGO_MANIFEST_DIR"))
            .workspace_root($crate::__private::workspace_root(
                ::core::env!("CARGO_MANIFEST_DIR"),
                ::core::file!(),
            ))
            .git_hash($crate::__private::first_set(&[
                ::core::option_env!("FLARE_GIT_HASH"),
                ::core::option_env!("GITHUB_SHA"),
                ::core::option_env!("CI_COMMIT_SHA"),
                ::core::option_env!("CIRCLE_SHA1"),
                ::core::option_env!("BITBUCKET_COMMIT"),
            ]))
    };
}

#[cfg(test)]
mod config_tests {
    use std::path::Path;

    #[test]
    fn config_finds_the_workspace_root() {
        // This crate lives in `crates/flareapp` of the workspace.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap();

        let found = crate::__private::workspace_root(env!("CARGO_MANIFEST_DIR"), file!());

        assert_eq!(Path::new(&found), root);
    }

    #[test]
    fn first_set_skips_missing_and_blank_values() {
        let first_set = crate::__private::first_set;

        assert_eq!(
            first_set(&[None, Some(" "), Some("abc"), Some("def")]),
            "abc"
        );
        assert_eq!(first_set(&[None, Some("")]), "");
    }
}

#[cfg(test)]
#[cfg(feature = "ureq")]
mod tests {
    use std::time::Duration;

    use flareapp_core::{Client, StartError};
    use flareapp_otlp::{LogRecord, Severity};

    use super::*;

    #[test]
    #[ignore = "sends a real log to Flare; needs FLARE_KEY"]
    fn sends_a_log_to_flare() {
        let config = Config::new()
            .debug(true)
            .default_transport(ureq::UreqTransport::new);
        let client = match Client::start(config) {
            Ok(client) => client,
            Err(StartError::NoApiKey) => panic!("set FLARE_KEY to run this test"),
            Err(error) => panic!("Flare did not start: {error}"),
        };

        client.send_log(
            module_path!(),
            LogRecord::new(
                Severity::Info,
                "Hello from the flareapp Rust client test suite".to_owned(),
            ),
        );

        assert!(client.flush(Duration::from_secs(15)));
    }
}

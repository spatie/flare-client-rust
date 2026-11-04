//! Reports `anyhow` errors to Flare.
//!
//! `anyhow::Error` doesn't implement `std::error::Error`, so
//! `flareapp::report_error` can't take it. Use [`report`] instead:
//!
//! ```no_run
//! fn load_config() -> anyhow::Result<String> {
//!     # Ok(String::new())
//! }
//!
//! if let Err(error) = load_config() {
//!     flareapp_anyhow::report(&error);
//! }
//! ```
//!
//! - **Message**: the whole context chain, like
//!   `loading config: No such file or directory`.
//! - **Exception class**: the struct or enum variant name of the root cause, from
//!   its `Debug` output. A `std::io::Error` gets its type name. `anyhow!("…")`
//!   errors have no type, so they get `anyhow::Error`.
//! - **Stack trace**: the one `anyhow` captured where the error was created. `anyhow`
//!   only captures it when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` is set;
//!   otherwise the stack trace is taken where the error is reported.

use std::backtrace::BacktraceStatus;
use std::panic::Location;

use flareapp_core::{Report, ReportId, erased_exception_class};

/// Reports an `anyhow::Error`.
///
/// Returns the tracking id of the report, or `None` when Flare is disabled or
/// `before_send` dropped the report.
#[track_caller]
pub fn report(error: &anyhow::Error) -> Option<ReportId> {
    report_with(error, |_| {})
}

/// Reports an `anyhow::Error`, and lets you change the report before it is sent.
#[track_caller]
pub fn report_with<F: FnOnce(&mut Report)>(
    error: &anyhow::Error,
    configure: F,
) -> Option<ReportId> {
    let client = flareapp_core::current()?;
    let mut report = Report::new(
        exception_class(error),
        format!("{error:#}"),
        Location::caller(),
    );

    let backtrace = error.backtrace();
    if backtrace.status() == BacktraceStatus::Captured {
        report.set_frames(Box::new(flareapp_backtrace::from_std_backtrace(
            backtrace.to_string(),
            &client,
        )));
    } else {
        report.set_frames(Box::new(flareapp_backtrace::capture(
            &client,
            Location::caller(),
        )));
    }

    configure(&mut report);
    client.send_report(report)
}

/// Returns the exception class of the root cause. A message error, made with
/// `anyhow!("…")`, has no type, so it gets `anyhow::Error`.
fn exception_class(error: &anyhow::Error) -> String {
    erased_exception_class(error.root_cause()).unwrap_or_else(|| "anyhow::Error".to_owned())
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::Context;
    use serde_json::Value;

    use flareapp_core::{Config, Request, Response, Transport, TransportError};

    use super::*;

    #[derive(Debug)]
    struct ConfigMissing;

    impl fmt::Display for ConfigMissing {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("config file is missing")
        }
    }

    impl std::error::Error for ConfigMissing {}

    #[derive(Debug, Clone, Default)]
    struct Recorder {
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl Transport for Recorder {
        fn send(&self, request: &Request) -> Result<Response, TransportError> {
            self.requests.lock().unwrap().push(request.clone());
            Ok(Response::new(201))
        }
    }

    #[test]
    fn names_errors_after_their_root_cause() {
        let error = anyhow::Error::new(ConfigMissing).context("starting the app");

        assert_eq!(exception_class(&error), "ConfigMissing");
    }

    #[test]
    fn names_message_errors_anyhow_error() {
        let error = anyhow::anyhow!("something broke");

        assert_eq!(exception_class(&error), "anyhow::Error");
    }

    #[test]
    fn names_io_errors_after_their_type() {
        let error = anyhow::Error::new(std::io::Error::other("disk full")).context("saving");

        assert!(exception_class(&error).ends_with("io::error::Error"));
    }

    #[test]
    fn reports_the_context_chain_as_the_message() {
        let recorder = Recorder::default();
        let flare =
            flareapp_core::init(Config::new().api_key("secret").transport(recorder.clone()));

        let error = Err::<(), _>(ConfigMissing)
            .context("loading config")
            .unwrap_err();
        let id = report(&error);

        flareapp_core::flush(Duration::from_secs(2));
        drop(flare);

        let requests = recorder.requests.lock().unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(id.is_some());
        assert_eq!(body["exceptionClass"], "ConfigMissing");
        assert_eq!(body["message"], "loading config: config file is missing");
        assert!(body["stacktrace"][0]["file"].is_string());
    }
}

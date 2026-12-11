//! Reports `anyhow` errors to Flare.
//!
//! `anyhow::Error` does not implement `std::error::Error`, so
//! `flareapp::report_error` cannot take an `anyhow::Error`. Use [`report`]
//! instead:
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
//! - **Exception class**: the name at the start of the root cause's `Debug`
//!   output, like a struct or enum variant name, or `reqwest::Error`. A
//!   `std::io::Error` gets its type name. `anyhow!("…")` errors have no type,
//!   so they get `anyhow::Error`.
//! - **Previous errors**: none. The report is named after the root cause, and the
//!   root cause has no cause. Every other error in the chain wraps the root cause,
//!   and the message already holds the text of the whole chain.
//! - **Stack trace**: the stack trace that `anyhow` captured where the error was
//!   created. `anyhow` captures a stack trace only when `RUST_BACKTRACE` or
//!   `RUST_LIB_BACKTRACE` is set. Without one, this crate captures the stack trace
//!   where you report the error. Both stack traces have the address of each
//!   frame, so Flare can resolve the frames of a stripped binary with an uploaded
//!   debug file.

use std::backtrace::BacktraceStatus;
use std::panic::Location;

use flareapp_core::{Report, ReportId, erased_exception_class};

/// Reports an `anyhow::Error`.
///
/// Returns the tracking id of the report, or `None` when the Flare client is
/// disabled or `before_send` dropped the report. Also returns `None` when the
/// queue was full or the worker thread had stopped, because the client then did
/// not queue the report.
#[track_caller]
pub fn report(error: &anyhow::Error) -> Option<ReportId> {
    report_with(error, |_| {})
}

/// Reports an `anyhow::Error`, and lets you change the report before it is sent.
///
/// Returns the tracking id of the report, or `None` when the Flare client is
/// disabled or `before_send` dropped the report. Also returns `None` when the
/// queue was full or the worker thread had stopped, because the client then did
/// not queue the report.
///
/// # Examples
///
/// ```no_run
/// # let error = anyhow::anyhow!("timeout");
/// flareapp_anyhow::report_with(&error, |report| {
///     report.set_context("payment", serde_json::json!({ "provider": "mollie" }));
/// });
/// ```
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

    match usable_backtrace(error) {
        Some(text) => report.set_frames(flareapp_backtrace::from_std_backtrace(text, &client)),
        None => report.set_frames(flareapp_backtrace::capture(&client)),
    }

    configure(&mut report);

    client.send_report(report)
}

/// Returns the text of the stack trace that `anyhow` captured, in the full format
/// of `{:#}`. The full format has the address of each frame. Returns `None` when
/// `anyhow` captured no stack trace.
fn usable_backtrace(error: &anyhow::Error) -> Option<String> {
    let backtrace = error.backtrace();

    (backtrace.status() == BacktraceStatus::Captured).then(|| format!("{backtrace:#}"))
}

/// Returns the exception class of the root cause. A message error, made with
/// `anyhow!("…")`, has no type, so it gets `anyhow::Error`.
fn exception_class(error: &anyhow::Error) -> String {
    erased_exception_class(error.root_cause()).unwrap_or_else(|| "anyhow::Error".to_owned())
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use anyhow::Context;

    use flareapp_core::test_support;

    use super::*;

    #[derive(Debug)]
    struct ConfigMissing;

    impl fmt::Display for ConfigMissing {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("config file is missing")
        }
    }

    impl std::error::Error for ConfigMissing {}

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

        let class = exception_class(&error);
        assert!(class.ends_with("io::error::Error"), "{class}");
    }

    /// Reports a `ConfigMissing` error with the context `loading config`. Returns
    /// the tracking id of the report, and the report that Flare got.
    fn report_with_context() -> (Option<ReportId>, serde_json::Value) {
        let error = Err::<(), _>(ConfigMissing)
            .context("loading config")
            .unwrap_err();
        let mut id = None;

        let transport = test_support::run(|config| config, || id = report(&error));

        (id, transport.bodies("/v1/errors").remove(0))
    }

    #[test]
    fn report_returns_the_tracking_id() {
        let (id, report) = report_with_context();

        assert_eq!(
            id.map(|id| id.to_string()).as_deref(),
            report["trackingUuid"].as_str()
        );
    }

    #[test]
    fn reports_the_root_cause_as_the_class() {
        assert_eq!(report_with_context().1["exceptionClass"], "ConfigMissing");
    }

    #[test]
    fn reports_the_context_chain_as_the_message() {
        assert_eq!(
            report_with_context().1["message"],
            "loading config: config file is missing"
        );
    }

    #[derive(Debug)]
    struct SavingFailed(std::io::Error);

    impl fmt::Display for SavingFailed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the invoice cannot be saved")
        }
    }

    impl std::error::Error for SavingFailed {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    /// The report is named after the root cause, so the errors above it are
    /// wrappers, not causes.
    #[test]
    fn reports_have_no_previous_errors() {
        let error = Err::<(), _>(SavingFailed(std::io::Error::other("disk full")))
            .context("closing the month")
            .unwrap_err();

        let transport = test_support::run(|config| config, || _ = report(&error));

        assert_eq!(transport.bodies("/v1/errors")[0].get("previous"), None);
    }

    #[test]
    fn reports_a_stack_trace() {
        let (_, report) = report_with_context();

        let frames = report["stacktrace"].as_array().map_or(0, Vec::len);
        assert!(frames > 0, "{report:#}");
    }

    /// The stack trace of `anyhow` is text, and only the full format of that text
    /// has addresses. Without stack traces, the report has a capture of the Flare
    /// client, which has addresses too.
    #[test]
    fn reports_the_addresses_of_the_stack_trace() {
        let (_, report) = report_with_context();

        test_support::assert_addresses_in_debug_images(&report);
    }
}

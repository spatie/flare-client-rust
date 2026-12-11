//! Turns the failures that Laravel reports into Flare error reports.

use std::backtrace::BacktraceStatus;
use std::error::Error;
use std::panic::Location;

use serde_json::Value;

use flareapp_core::{Frame, PreviousError, Report, erased_exception_class};

use crate::request;

/// The exception class of a panic, the same class as the panic hook of Flare
/// sends.
const PANIC_CLASS: &str = "Panic";

/// The most frames that [`called_from_report`] reads. The reporter runs about 15
/// frames below a call of `laravel::report()`.
const MAX_REPORT_FRAMES: usize = 48;

/// The function behind `laravel::report()`, as the call stack names it.
const REPORT_FUNCTION: &str = "laravel::error::report";

/// Sends a failure that Laravel reports to Flare.
///
/// Laravel calls this function for each error with a `5xx` status: failed
/// requests, jobs, scheduled tasks and workflows, and calls of
/// `laravel::report()`. The report is handled when the app called
/// `laravel::report()`, and not handled otherwise.
pub(crate) fn report(error: &laravel::Error) {
    let Some(client) = flareapp_core::active_client() else {
        return;
    };

    let mut report = build(error);
    if let Some(text) = usable_backtrace(error) {
        report.set_frames(flareapp_backtrace::from_std_backtrace(text, &client));
    }
    report.set_handled(!is_panic(error) && called_from_report());
    request::add_request_data(&mut report);
    add_laravel_context(&mut report);

    client.send_report(report);
}

/// Builds the report of an error. The class is the type that the error had when
/// it became a `laravel::Error`. The message has the whole chain of causes. The
/// place of the report is the place where the error started, or the place of the
/// panic.
///
/// The previous errors of the report are the causes of the error, see
/// [`previous_errors`]. A panic has no causes, so its report has no previous
/// errors.
fn build(error: &laravel::Error) -> Report {
    let (class, message, place, previous) = if is_panic(error) {
        let text = error.to_string();
        let (place, message) = parse_panic(&text);

        (PANIC_CLASS, message.to_owned(), place, Vec::new())
    } else {
        let place = error.location().map(Frame::from_location);
        let previous = previous_errors(error).collect();

        (error.type_name(), format!("{error:#}"), place, previous)
    };

    // `Report::new` needs a place, and the place of this call is not the place of
    // the error. So the report always gets its own place.
    let mut report = Report::new(class, message, Location::caller());
    report.set_location(place.unwrap_or_else(unknown_place));
    report.set_previous(previous);

    report
}

/// Returns the causes of an error, the direct cause first: the errors in the
/// chain below the error that names the report.
///
/// The chain of a `laravel::Error` starts with its context messages, and the
/// message of the report already holds their text. `laravel::Error` does not tell
/// which error in the chain has the type of [`laravel::Error::type_name`]. So the
/// error that names the report is the first error in the chain that is not a
/// context message. Every error below it is a cause, also an error without a
/// class.
///
/// An error whose `Debug` output has no name, like `"text"`, counts as a context
/// message. When the error that names the report has such a `Debug` output, its
/// direct cause is taken as the error that names the report, and that cause is
/// left out.
fn previous_errors(error: &laravel::Error) -> impl Iterator<Item = PreviousError> + '_ {
    error
        .chain()
        .skip_while(|&entry| is_context_message(entry))
        .skip(1)
        .map(PreviousError::from_error)
}

/// Returns `true` when an error in the chain is a context message: an error
/// without a class, because [`erased_exception_class`] reads no name from its
/// `Debug` output, or a message of `laravel::Error::context`. Laravel keeps such
/// a message in a private `Message` type, whose `Debug` output is
/// `Message("the text")`.
fn is_context_message(entry: &(dyn Error + 'static)) -> bool {
    match erased_exception_class(entry).as_deref() {
        None => true,
        Some("Message") => format!("{entry:?}") == format!("Message({:?})", entry.to_string()),
        Some(_) => false,
    }
}

/// Returns the frame of an error whose place is unknown, like an error that
/// Laravel boxed. Flare needs at least one frame.
fn unknown_place() -> Frame {
    Frame {
        file: "<unknown>".to_owned(),
        line_number: 0,
        column_number: None,
        method: None,
        class: None,
        is_application_frame: false,
        instruction_addr: None,
    }
}

/// Returns the text of the stack trace of the error. Laravel captures that stack
/// trace where the error became a `laravel::Error`, and only when
/// `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` turns stack traces on.
///
/// The text is in the full format of `{:#}`, which has the address of each frame.
/// So Flare can resolve the frames with an uploaded debug file, also for a
/// stripped binary.
///
/// Returns `None` for a panic, because that stack trace starts where Laravel
/// caught the panic.
fn usable_backtrace(error: &laravel::Error) -> Option<String> {
    if is_panic(error) {
        return None;
    }

    error
        .backtrace()
        .filter(|backtrace| backtrace.status() == BacktraceStatus::Captured)
        .map(|backtrace| format!("{backtrace:#}"))
}

/// Returns `true` when the error is a panic that Laravel caught.
fn is_panic(error: &laravel::Error) -> bool {
    error.type_name().ends_with("errors::panic::Panic")
}

/// Reads the place and the message of a panic from its text. Laravel writes a
/// panic as `panic at src/orders.rs:10:13: the message`, or as `panic: the
/// message` when the place is unknown.
fn parse_panic(text: &str) -> (Option<Frame>, &str) {
    if let Some(rest) = text.strip_prefix("panic at ") {
        // The message can hold `: ` too, so the first place that parses wins.
        for (index, _) in rest.match_indices(": ") {
            let (place, message) = rest.split_at(index);
            if let Some(frame) = parse_place(place) {
                return (Some(frame), message.get(2..).unwrap_or_default());
            }
        }
    }

    (None, text.strip_prefix("panic: ").unwrap_or(text))
}

/// Parses `file:line:column` into a frame.
fn parse_place(place: &str) -> Option<Frame> {
    let mut parts = place.rsplitn(3, ':');
    let column = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    let file = parts.next().filter(|file| !file.is_empty())?;

    Some(Frame {
        file: file.to_owned(),
        line_number: line,
        column_number: Some(column),
        method: None,
        class: None,
        is_application_frame: true,
        instruction_addr: None,
    })
}

/// Returns `true` when `laravel::report()` is on the call stack, so the app
/// reported the error itself. laravel-flare reads the call stack of PHP for the
/// same reason.
///
/// Laravel sends every failure through the same reporter, and the reporter only
/// gets the error. So the call stack is the only place that tells a call of
/// `laravel::report()` apart from a failed request or job.
///
/// A binary without symbols has no function names, for example a build with
/// `strip = true`. This function then returns `false` for every report.
fn called_from_report() -> bool {
    let mut found = false;
    let mut frames = 0;

    backtrace::trace(|frame| {
        backtrace::resolve_frame(frame, |symbol| {
            if let Some(name) = symbol.name()
                && is_report_function(&format!("{name:#}"))
            {
                found = true;
            }
        });
        frames += 1;

        !found && frames < MAX_REPORT_FRAMES
    });

    found
}

/// Returns `true` for the name of `laravel::report()`, with or without the
/// generic arguments that newer symbol names have.
fn is_report_function(name: &str) -> bool {
    name.strip_prefix(REPORT_FUNCTION)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::<") || rest.starts_with('<'))
}

/// Adds the values of the Laravel context, as the PHP client does.
fn add_laravel_context(report: &mut Report) {
    if laravel::context::Context::current().is_none() {
        return;
    }

    let values = laravel::context::all();
    if !values.is_empty() {
        report.set_attribute("context.laravel", Value::Object(values));
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::io;

    use super::*;

    #[derive(Debug)]
    struct QueryError(io::Error);

    impl fmt::Display for QueryError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the query failed")
        }
    }

    impl Error for QueryError {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    /// Returns the class and the message of each previous error of a report.
    fn previous(report: &Report) -> Vec<(&str, &str)> {
        report
            .previous()
            .iter()
            .map(|previous| (previous.exception_class.as_str(), previous.message.as_str()))
            .collect()
    }

    #[test]
    fn reports_the_causes_of_an_error_as_previous_errors() {
        let error = laravel::Error::from(QueryError(io::Error::other("disk full")));

        let report = build(&error);

        assert_eq!(previous(&report).len(), 1);
        assert!(previous(&report)[0].0.ends_with("io::error::Error"));
        assert_eq!(previous(&report)[0].1, "disk full");
    }

    #[test]
    fn reports_of_an_error_with_a_context_leave_out_the_context_and_the_error() {
        let error = laravel::Error::from(QueryError(io::Error::other("disk full")))
            .context("loading the invoice");

        let report = build(&error);

        assert!(report.exception_class().ends_with("QueryError"));
        assert_eq!(previous(&report).len(), 1);
        assert_eq!(previous(&report)[0].1, "disk full");
    }

    #[derive(Debug)]
    struct LookupFailed(Box<dyn Error + Send + Sync>);

    impl fmt::Display for LookupFailed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the lookup failed")
        }
    }

    impl Error for LookupFailed {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(self.0.as_ref())
        }
    }

    #[test]
    fn reports_keep_causes_without_a_class() {
        let error = laravel::Error::from(LookupFailed("no such row".into())).context("loading");

        let report = build(&error);

        assert_eq!(previous(&report), [("Error", "no such row")]);
    }

    /// An error whose `Debug` output has no name.
    struct Nameless(QueryError);

    impl fmt::Debug for Nameless {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("\"the lookup failed\"")
        }
    }

    impl fmt::Display for Nameless {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the lookup failed")
        }
    }

    impl Error for Nameless {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    /// The client cannot tell an error without a class from a context message.
    /// So the client takes the direct cause, the `QueryError`, as the error that
    /// names the report, and leaves that cause out.
    #[test]
    fn reports_of_an_error_without_a_class_leave_out_its_direct_cause() {
        let error = laravel::Error::from(Nameless(QueryError(io::Error::other("disk full"))));

        let report = build(&error);

        assert_eq!(previous(&report).len(), 1);
        assert_eq!(previous(&report)[0].1, "disk full");
    }

    #[test]
    fn reports_of_an_error_without_a_cause_have_no_previous_errors() {
        let report = build(&laravel::Error::msg("the lookup broke").context("loading"));

        assert_eq!(report.previous(), []);
    }

    #[test]
    fn laravel_contexts_are_context_messages() {
        let error = laravel::Error::msg("the lookup broke").context("loading the invoice");

        assert!(error.chain().all(is_context_message));
    }

    #[test]
    fn reads_the_place_and_the_message_of_a_panic() {
        let (frame, message) = parse_panic("panic at src/orders.rs:10:13: the card: declined");

        let frame = frame.unwrap();
        assert_eq!(
            (frame.file.as_str(), frame.line_number, frame.column_number),
            ("src/orders.rs", 10, Some(13))
        );
        assert_eq!(message, "the card: declined");
    }

    #[test]
    fn a_panic_without_a_place_keeps_its_message() {
        assert_eq!(parse_panic("panic: it broke"), (None, "it broke"));
    }

    #[test]
    fn a_text_that_is_not_a_panic_stays_as_it_is() {
        assert_eq!(parse_panic("something else"), (None, "something else"));
    }

    #[test]
    fn knows_the_names_of_the_report_function() {
        assert!(is_report_function("laravel::error::report"));
        assert!(is_report_function(
            "laravel::error::report::<std::io::error::Error>"
        ));
        assert!(!is_report_function("laravel::error::report_all"));
        assert!(!is_report_function("laravel::error::reporter"));
    }
}

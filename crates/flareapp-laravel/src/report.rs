//! Turns the failures that Laravel reports into Flare error reports.

use std::panic::Location;

use serde_json::Value;

use flareapp_core::{Frame, Report};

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
    report.set_handled(!is_panic(error) && called_from_report());
    request::add_request_data(&mut report);
    add_laravel_context(&mut report);

    client.send_report(report);
}

/// Builds the report of an error. The class is the type that the error had when
/// it became a `laravel::Error`. The message has the whole chain of causes. The
/// only frame is the place where the error started.
fn build(error: &laravel::Error) -> Report {
    if is_panic(error) {
        let text = error.to_string();
        let (location, message) = parse_panic(&text);
        let mut report = Report::new(PANIC_CLASS, message, Location::caller());
        if let Some(location) = location {
            report.set_location(location);
        }

        return report;
    }

    // An error without a location, like an error that Laravel boxed, gets the
    // place of this call. That frame is not application code.
    let location = error.location().unwrap_or_else(Location::caller);

    Report::new(error.type_name(), format!("{error:#}"), location)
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
    use super::*;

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

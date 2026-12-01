//! Adds the arguments of the process to the command span of Laravel.
//!
//! Laravel records each command in a span, but the span has no arguments. The PHP
//! client of Flare sends the arguments of a command in `process.command_args`, so
//! this crate does the same. Laravel has no hook between the start of the command
//! span and the command itself. So the span processor adds the arguments when the
//! command span ends, with [`add_command_args`].

use flareapp_otlp::{AnyValue, Span, find_attribute};

use crate::spans::LARAVEL_SCOPE;

/// The target of the command spans of Laravel.
const COMMAND_TARGET: &str = "laravel::console";

/// The attribute with the arguments of the command.
const COMMAND_ARGS: &str = "process.command_args";

/// Sets `process.command_args` on the command span of the process: the arguments
/// of the process without the program, like `["posts:publish", "--force"]`.
///
/// Only a command span that is the first span of its trace in this process gets
/// the arguments. That span has no parent, or a parent in another process, from
/// the `TRACEPARENT` variable. A command span inside another span runs in the
/// process of that span, like a command that a test runs with `app.command(..)`.
/// The arguments of the process do not belong to that command span. The scheduler
/// starts the command of a task as a new process, so that command span gets the
/// arguments of the new process, like `["--no-interaction", "posts:publish"]`. A
/// command span that already has `process.command_args` keeps the value of
/// Laravel.
pub(crate) fn add_command_args(span: &mut Span) {
    if is_command_of_the_process(span) && find_attribute(&span.attributes, COMMAND_ARGS).is_none() {
        let args: Vec<String> = flareapp_core::command_args()
            .iter()
            .skip(1)
            .cloned()
            .collect();
        flareapp_core::set_span_attribute(span, COMMAND_ARGS, args);
    }
}

/// Returns `true` when `span` is a command span of Laravel, and the first span of
/// its trace in this process.
fn is_command_of_the_process(span: &Span) -> bool {
    let is_laravel = span
        .scope
        .as_ref()
        .is_some_and(|scope| scope.name == LARAVEL_SCOPE);
    let is_command = find_attribute(&span.attributes, "target").and_then(AnyValue::as_str)
        == Some(COMMAND_TARGET);

    is_laravel && is_command && flareapp_core::is_local_root(span)
}

#[cfg(test)]
mod tests {
    use flareapp_core::sampled_span_flags;
    use flareapp_otlp::{InstrumentationScope, KeyValue, SpanId, SpanKind, TraceId};

    use super::*;

    /// Returns a span of the scope `laravel` with the target `target`, and without
    /// a parent.
    fn laravel_span(target: &'static str) -> Span {
        Span {
            attributes: vec![KeyValue::new("target", target)],
            flags: sampled_span_flags(false),
            scope: Some(InstrumentationScope::new(LARAVEL_SCOPE, "")),
            ..Span::new(
                TraceId::random(),
                SpanId::random(),
                "posts:publish",
                SpanKind::Internal,
            )
        }
    }

    /// Returns `span` with a parent span. `is_remote` is `true` when the parent span
    /// is in another process.
    fn with_parent(span: Span, is_remote: bool) -> Span {
        Span {
            parent_span_id: Some(SpanId::random()),
            flags: sampled_span_flags(is_remote),
            ..span
        }
    }

    fn command_args(span: &Span) -> Option<&AnyValue> {
        find_attribute(&span.attributes, COMMAND_ARGS)
    }

    /// Returns the arguments of this test process, without the program.
    fn args_of_this_process() -> AnyValue {
        AnyValue::from(std::env::args().skip(1).collect::<Vec<String>>())
    }

    #[test]
    fn the_root_command_span_gets_the_arguments_of_the_process() {
        let mut span = laravel_span(COMMAND_TARGET);

        add_command_args(&mut span);

        assert_eq!(command_args(&span), Some(&args_of_this_process()));
    }

    #[test]
    fn a_command_span_with_a_remote_parent_gets_the_arguments() {
        let mut span = with_parent(laravel_span(COMMAND_TARGET), true);

        add_command_args(&mut span);

        assert_eq!(command_args(&span), Some(&args_of_this_process()));
    }

    #[test]
    fn a_command_span_inside_another_span_gets_no_arguments() {
        let mut span = with_parent(laravel_span(COMMAND_TARGET), false);

        add_command_args(&mut span);

        assert_eq!(command_args(&span), None);
    }

    #[test]
    fn a_span_that_is_not_a_command_span_of_laravel_gets_no_arguments() {
        let mut request = laravel_span("laravel::request");
        let mut other_scope = Span {
            scope: None,
            ..laravel_span(COMMAND_TARGET)
        };

        add_command_args(&mut request);
        add_command_args(&mut other_scope);

        assert_eq!(command_args(&request), None);
        assert_eq!(command_args(&other_scope), None);
    }

    #[test]
    fn a_command_span_keeps_the_arguments_that_laravel_set() {
        let mut span = laravel_span(COMMAND_TARGET);
        span.attributes
            .push(KeyValue::new(COMMAND_ARGS, vec!["import"]));

        add_command_args(&mut span);

        assert_eq!(command_args(&span), Some(&AnyValue::from(vec!["import"])));
    }
}

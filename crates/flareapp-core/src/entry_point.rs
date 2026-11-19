//! The entry point of a report, log or trace: what started the work, as Flare
//! wants to know it.
//!
//! Flare groups and filters by entry point, and only accepts three kinds: web
//! requests, commands and queued jobs. [`EntryPoint`] turns one of them into the
//! `flare.entry_point.*` attributes.
//!
//! The entry point of a piece of work comes from one of three places, in this
//! order:
//!
//! 1. The scope, when the app or an integration set one with
//!    [`Scope::set_entry_point`](crate::Scope::set_entry_point).
//! 2. The closest `tracing` span around the work that describes one: the `server`
//!    span of a request, the `consumer` span of a job, or a span with
//!    `flare.span_type = "command"`. The `tracing` integration stores it on the
//!    span as a [`SpanEntryPoint`].
//! 3. The command line of the process.

use std::borrow::Cow;

use tracing_subscriber::Registry;
use tracing_subscriber::registry::LookupSpan;

use crate::process::executable_name;
use crate::scope::scope_entry_point;

/// The handler type of the process entry point, for a binary without a handler
/// of its own. Flare's protocol uses `php_script` for the same case in PHP.
const BINARY_HANDLER_TYPE: &str = "rust_binary";

/// What started the work that a report belongs to: a web request, a command, or a
/// queued job. Flare requires one, and groups and filters errors by it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct EntryPoint {
    kind: EntryPointKind,
    value: String,
    handler_identifier: Option<String>,
    handler_name: Option<String>,
    handler_type: Option<String>,
}

/// The kinds of entry point Flare accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryPointKind {
    Web,
    Cli,
    Queue,
}

impl EntryPoint {
    /// A web request. `url` is the full URL of the request.
    pub fn web<S: Into<String>>(url: S) -> Self {
        Self::new(EntryPointKind::Web, url.into())
    }

    /// A command. `command_line` is the command with its arguments.
    pub fn cli<S: Into<String>>(command_line: S) -> Self {
        Self::new(EntryPointKind::Cli, command_line.into())
    }

    /// A queued job. `job` is the name of the job.
    pub fn queue<S: Into<String>>(job: S) -> Self {
        Self::new(EntryPointKind::Queue, job.into())
    }

    /// A command with the command line of this process. It is the entry point of
    /// work outside a request, job or command span.
    ///
    /// Use it to name the command when your app can't use a command span, like a
    /// subcommand:
    ///
    /// ```
    /// use flareapp_core::EntryPoint;
    ///
    /// flareapp_core::configure_scope(|scope| {
    ///     scope.set_entry_point(EntryPoint::current_process().handler_identifier("import"));
    /// });
    /// ```
    pub fn current_process() -> Self {
        Self::cli(crate::command_line())
    }

    /// Picks the entry point of a piece of work: the one of the scope, else the
    /// one of the closest `tracing` span, else the command line of this process.
    pub(crate) fn pick<'a>(
        scope: Option<&'a EntryPoint>,
        span: Option<&'a EntryPoint>,
    ) -> Cow<'a, EntryPoint> {
        scope
            .or(span)
            .map_or_else(|| Cow::Owned(Self::current_process()), Cow::Borrowed)
    }

    fn new(kind: EntryPointKind, value: String) -> Self {
        Self {
            kind,
            value,
            handler_identifier: None,
            handler_name: None,
            handler_type: None,
        }
    }

    /// Sets the identifier Flare groups by, like the route `GET /users/{id}`, a
    /// command name, or a job name.
    pub fn handler_identifier<S: Into<String>>(mut self, identifier: S) -> Self {
        self.handler_identifier = Some(identifier.into());
        self
    }

    /// Sets the code that handles the work, like a controller or a job type.
    pub fn handler_name<S: Into<String>>(mut self, name: S) -> Self {
        self.handler_name = Some(name.into());
        self
    }

    /// Sets the kind of handler, prefixed with the framework, like `axum_route`.
    pub fn handler_type<S: Into<String>>(mut self, handler_type: S) -> Self {
        self.handler_type = Some(handler_type.into());
        self
    }

    /// Returns the `flare.entry_point.*` attributes.
    ///
    /// Flare lists work under its handler identifier, so an entry point without
    /// one gets the default of Flare's protocol: the path for a web request, the
    /// executable name for a command, and the job name for a job.
    pub fn attributes(&self) -> Vec<(&'static str, String)> {
        let kind = match self.kind {
            EntryPointKind::Web => "web",
            EntryPointKind::Cli => "cli",
            EntryPointKind::Queue => "queue",
        };

        let default_identifier = match self.kind {
            _ if self.handler_identifier.is_some() => None,
            EntryPointKind::Web => Some(url_path(&self.value).to_owned()),
            EntryPointKind::Cli => executable_name().map(str::to_owned),
            EntryPointKind::Queue => Some(self.value.clone()),
        };
        let default_type = (self.kind == EntryPointKind::Cli && default_identifier.is_some())
            .then(|| BINARY_HANDLER_TYPE.to_owned());

        let mut attributes = vec![
            ("flare.entry_point.type", kind.to_owned()),
            ("flare.entry_point.value", self.value.clone()),
        ];
        let handler = [
            (
                "flare.entry_point.handler.identifier",
                self.handler_identifier.clone().or(default_identifier),
            ),
            ("flare.entry_point.handler.name", self.handler_name.clone()),
            (
                "flare.entry_point.handler.type",
                self.handler_type.clone().or(default_type),
            ),
        ];
        attributes.extend(
            handler
                .into_iter()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        );
        attributes
    }
}

/// Returns the path of a URL, without the query and fragment: `/users/7` for
/// `https://shop.test/users/7?tab=orders`.
fn url_path(url: &str) -> &str {
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.find('/').and_then(|start| rest.get(start..)),
        None => Some(url),
    };
    let path = path.unwrap_or("/");

    path.split(['?', '#']).next().unwrap_or(path)
}

/// The entry point that a `tracing` span describes, kept in the span's
/// extensions.
///
/// The `tracing` integration stores it on spans that start a piece of work: the
/// `server` span of a request, the `consumer` span of a job, or a command span.
/// Reports and logs inside the span get it, unless the scope has an entry point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanEntryPoint(pub EntryPoint);

/// Returns the entry point of the closest span around the current code that
/// describes one, or `None` without such a span.
///
/// The spans live in the subscriber, so this asks the current span's subscriber
/// for its `Registry`. That works with every subscriber built on
/// `tracing_subscriber::registry()`.
pub fn current_span_entry_point() -> Option<EntryPoint> {
    tracing::Span::current()
        .with_subscriber(|(id, dispatch)| {
            let registry = dispatch.downcast_ref::<Registry>()?;
            registry.span(id)?.scope().find_map(|span| {
                span.extensions()
                    .get::<SpanEntryPoint>()
                    .map(|entry_point| entry_point.0.clone())
            })
        })
        .flatten()
}

/// Returns the entry point of the current work, for a span that starts here and
/// may describe one itself.
///
/// The scope wins, then `span`, then the command line of the process: the same
/// order as for reports and logs.
pub fn resolve_entry_point(span: Option<&EntryPoint>) -> EntryPoint {
    let scope = scope_entry_point();
    EntryPoint::pick(scope.as_ref(), span).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribute(entry_point: &EntryPoint, key: &str) -> Option<String> {
        entry_point
            .attributes()
            .into_iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value)
    }

    #[test]
    fn a_set_identifier_wins() {
        let entry_point = EntryPoint::cli("my-app import").handler_identifier("import");

        assert_eq!(
            attribute(&entry_point, "flare.entry_point.handler.identifier").as_deref(),
            Some("import")
        );
        assert_eq!(
            attribute(&entry_point, "flare.entry_point.handler.type"),
            None
        );
    }

    #[test]
    fn commands_default_to_the_executable_name() {
        let entry_point = EntryPoint::cli("my-app import");

        assert_eq!(
            attribute(&entry_point, "flare.entry_point.handler.identifier").as_deref(),
            executable_name()
        );
        assert_eq!(
            attribute(&entry_point, "flare.entry_point.handler.type").as_deref(),
            Some("rust_binary")
        );
    }

    #[test]
    fn jobs_default_to_the_job_name() {
        let entry_point = EntryPoint::queue("send-invoice");

        assert_eq!(
            attribute(&entry_point, "flare.entry_point.handler.identifier").as_deref(),
            Some("send-invoice")
        );
    }

    #[test]
    fn web_requests_default_to_the_path() {
        let entry_point = EntryPoint::web("https://shop.test/users/7?tab=orders");

        assert_eq!(
            attribute(&entry_point, "flare.entry_point.handler.identifier").as_deref(),
            Some("/users/7")
        );
    }

    #[test]
    fn reads_the_path_of_a_url() {
        assert_eq!(
            url_path("https://shop.test/users/7?tab=orders#top"),
            "/users/7"
        );
        assert_eq!(url_path("https://shop.test"), "/");
        assert_eq!(url_path("/users/7?tab=orders"), "/users/7");
    }

    #[test]
    fn the_scope_wins_over_the_span() {
        let scope = EntryPoint::queue("send-invoice");
        let span = EntryPoint::web("https://shop.test/users/7");

        assert_eq!(*EntryPoint::pick(Some(&scope), Some(&span)), scope);
        assert_eq!(*EntryPoint::pick(None, Some(&span)), span);
        assert_eq!(*EntryPoint::pick(None, None), EntryPoint::current_process());
    }
}

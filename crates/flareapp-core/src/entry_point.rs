//! The entry point of a report: what started the work, as Flare wants to know it.
//!
//! Flare groups and filters errors by entry point, and only accepts three kinds:
//! web requests, commands and queued jobs. [`EntryPoint`] turns one of them into
//! the `flare.entry_point.*` attributes of a report. Integrations like
//! `flareapp-tower` set it on the scope; without one, a report gets the command
//! line of the process.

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

    /// The command line of this process, used when no other entry point is set.
    pub(crate) fn current_process() -> Self {
        Self::cli(crate::command_line())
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
    pub(crate) fn attributes(&self) -> Vec<(&'static str, String)> {
        let kind = match self.kind {
            EntryPointKind::Web => "web",
            EntryPointKind::Cli => "cli",
            EntryPointKind::Queue => "queue",
        };

        let mut attributes = vec![
            ("flare.entry_point.type", kind.to_owned()),
            ("flare.entry_point.value", self.value.clone()),
        ];
        let handler = [
            (
                "flare.entry_point.handler.identifier",
                &self.handler_identifier,
            ),
            ("flare.entry_point.handler.name", &self.handler_name),
            ("flare.entry_point.handler.type", &self.handler_type),
        ];
        attributes.extend(
            handler
                .into_iter()
                .filter_map(|(key, value)| value.clone().map(|value| (key, value))),
        );
        attributes
    }
}

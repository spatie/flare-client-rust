//! Gives each request, command, job, scheduled task, tick and workflow of Laravel
//! a Flare scope of its own.
//!
//! Laravel runs each piece of work in a `tracing` span, but not in a Flare scope.
//! Without a scope per piece of work, the breadcrumbs, the glows and the user of
//! every request land in the app-wide scope. Each report then shows the data of
//! other requests, also the data of other users.
//!
//! [`WorkScopeLayer`] stores a [`Scope`] on each work span of Laravel. The scope
//! source of this module, [`SOURCE`], finds that scope from the current span. The
//! Flare client then adds breadcrumbs and glows to the scope of the current piece
//! of work, and a report reads the scopes of the work spans around the report.
//!
//! The layer also reads the fields of each work span:
//!
//! - The request ID of a request goes to the scope as `laravel.request.id`.
//! - The ID, the name, the queue, the connection and the attempt of a job go to
//!   the scope as the `laravel.job.*` attributes that Flare shows for Laravel jobs.
//! - A command, a scheduled task and a tick get a command entry point with their
//!   name, like `posts:publish`, and the handler type `laravel_command`. A job
//!   gets the handler type `laravel_job`.

use std::fmt;
use std::sync::{Mutex, PoisonError};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use flareapp_core::{ChangeScope, ReadScope, Scope, ScopeSource};

use crate::FRAMEWORK;
use crate::registry_span::with_registry_span;

/// The scope source that finds the scope of the current piece of work.
pub(crate) const SOURCE: ScopeSource = ScopeSource {
    change: change_innermost,
    read: read_from_the_root,
};

/// The Flare scope of one work span, stored in the extensions of the span.
#[derive(Debug)]
struct WorkScope(Mutex<Scope>);

/// A `tracing` layer that stores a new Flare scope on each work span of Laravel.
#[derive(Debug)]
pub(crate) struct WorkScopeLayer;

impl<S> Layer<S> for WorkScopeLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        let metadata = attributes.metadata();
        let Some(kind) = work_kind(metadata) else {
            return;
        };
        let Some(span) = context.span(id) else {
            return;
        };

        let mut fields = WorkFields::default();
        attributes.record(&mut fields);
        let mut scope = Scope::default();
        match kind {
            WorkKind::Request => {
                if let Some(id) = fields.get("id") {
                    scope.set_attribute("laravel.request.id", id);
                }
            }
            WorkKind::Job => {
                set_job_attributes(&mut scope, &fields);
                flareapp_tracing::set_entry_fields(&span, [("flare.framework.name", FRAMEWORK)]);
            }
            WorkKind::Command(name_field) => {
                let name = fields.get(name_field).unwrap_or(metadata.name());
                flareapp_tracing::set_entry_fields(
                    &span,
                    [
                        ("flare.span_type", "command"),
                        ("otel.name", name),
                        ("flare.framework.name", FRAMEWORK),
                    ],
                );
            }
            WorkKind::Workflow => {}
        }
        span.extensions_mut().replace(WorkScope(Mutex::new(scope)));
    }
}

/// The kinds of work spans of Laravel.
#[derive(Debug, Clone, Copy)]
enum WorkKind {
    Request,
    Job,
    /// A command, a scheduled task or a tick, with the field that holds its name.
    Command(&'static str),
    /// A workflow or a workflow step.
    Workflow,
}

/// Returns the kind of the work span with `metadata`, or `None` for other spans.
fn work_kind(metadata: &Metadata<'_>) -> Option<WorkKind> {
    let kind = match (metadata.target(), metadata.name()) {
        ("laravel::request", "request") => WorkKind::Request,
        ("laravel::queue", "job") => WorkKind::Job,
        ("laravel::console", "command") => WorkKind::Command("command"),
        ("laravel::schedule", "scheduled_task") => WorkKind::Command("task"),
        ("laravel::tick", "tick") => WorkKind::Command("tick"),
        ("laravel::workflow", "workflow" | "step") => WorkKind::Workflow,
        _ => return None,
    };

    Some(kind)
}

/// Puts the fields of a job span on `scope`, with the names of the `laravel.job.*`
/// attributes that Flare shows for the jobs of Laravel.
fn set_job_attributes(scope: &mut Scope, fields: &WorkFields) {
    let names = [
        ("id", "laravel.job.uuid"),
        ("job", "laravel.job.name"),
        ("queue", "laravel.job.queue.name"),
        ("connection", "laravel.job.queue.connection_name"),
    ];
    for (field, attribute) in names {
        if let Some(value) = fields.get(field) {
            scope.set_attribute(attribute, value);
        }
    }
    if let Some(attempt) = fields
        .get("attempt")
        .and_then(|attempt| attempt.parse::<u64>().ok())
    {
        scope.set_attribute("laravel.job.attempts", attempt);
    }
}

/// The fields of a work span that this module reads, as text.
#[derive(Debug, Default)]
struct WorkFields(Vec<(&'static str, String)>);

impl WorkFields {
    /// The fields that this module reads.
    const NAMES: [&'static str; 8] = [
        "id",
        "command",
        "task",
        "tick",
        "job",
        "queue",
        "connection",
        "attempt",
    ];

    /// Returns the value of the field `name`, when the span sets the field.
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find_map(|(field, value)| (*field == name).then_some(value.as_str()))
    }

    /// Stores the value of `field` when this module reads the field. `value`
    /// only runs for those fields, so other fields are not formatted.
    fn push<F: FnOnce() -> String>(&mut self, field: &Field, value: F) {
        if let Some(name) = Self::NAMES.iter().find(|name| **name == field.name()) {
            self.0.push((name, value()));
        }
    }
}

impl Visit for WorkFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, || value.to_owned());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field, || value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, || value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.push(field, || format!("{value:?}"));
    }
}

/// Runs `change` on the scope of the innermost work span around the current
/// span. Does not run `change` outside a work span.
fn change_innermost(change: &mut ChangeScope<'_>) {
    with_registry_span(&tracing::Span::current(), |span| {
        for span in span.scope() {
            let extensions = span.extensions();
            if let Some(work) = extensions.get::<WorkScope>() {
                change(&mut work.0.lock().unwrap_or_else(PoisonError::into_inner));

                return;
            }
        }
    });
}

/// Returns `true` when the current span is a work span or sits inside a work
/// span.
#[cfg(feature = "database")]
pub(crate) fn inside_work() -> bool {
    with_registry_span(&tracing::Span::current(), |span| {
        span.scope()
            .any(|span| span.extensions().get::<WorkScope>().is_some())
    })
    .unwrap_or(false)
}

/// Runs `read` on the scope of each work span around the current span, the
/// outermost work span first.
fn read_from_the_root(read: &mut ReadScope<'_>) {
    with_registry_span(&tracing::Span::current(), |span| {
        for span in span.scope().from_root() {
            if let Some(work) = span.extensions().get::<WorkScope>() {
                read(&work.0.lock().unwrap_or_else(PoisonError::into_inner));
            }
        }
    });
}

#[cfg(all(test, feature = "database"))]
mod tests {
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    /// Runs `check` with a subscriber that has the layer of this module.
    fn with_layer<F: FnOnce()>(check: F) {
        tracing::subscriber::with_default(Registry::default().with(WorkScopeLayer), check);
    }

    #[test]
    fn a_span_inside_a_request_is_inside_work() {
        with_layer(|| {
            let _request = tracing::info_span!(target: "laravel::request", "request").entered();
            let _query = tracing::debug_span!(target: "laravel::db", "db_query").entered();

            assert!(inside_work());
        });
    }

    #[test]
    fn other_spans_are_not_inside_work() {
        with_layer(|| {
            assert!(!inside_work());

            let _worker = tracing::info_span!(target: "laravel::queue", "worker").entered();
            assert!(!inside_work());
        });
    }
}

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

use std::sync::{Mutex, PoisonError};

use tracing::span::{Attributes, Id};
use tracing::{Metadata, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use flareapp_core::{ChangeScope, ReadScope, Scope, ScopeSource};

/// The target and the name of each work span of Laravel.
const WORK_SPANS: [(&str, &str); 7] = [
    ("laravel::request", "request"),
    ("laravel::console", "command"),
    ("laravel::queue", "job"),
    ("laravel::schedule", "scheduled_task"),
    ("laravel::tick", "tick"),
    ("laravel::workflow", "workflow"),
    ("laravel::workflow", "step"),
];

/// The scope source that finds the scope of the current piece of work.
pub(crate) const SOURCE: ScopeSource = ScopeSource {
    change: change_innermost,
    read: read_from_the_root,
};

/// The Flare scope of one work span, stored in the extensions of the span.
#[derive(Debug, Default)]
struct WorkScope(Mutex<Scope>);

/// A `tracing` layer that stores a new Flare scope on each work span of Laravel.
#[derive(Debug)]
pub(crate) struct WorkScopeLayer;

impl<S> Layer<S> for WorkScopeLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        if is_work_span(attributes.metadata())
            && let Some(span) = context.span(id)
        {
            span.extensions_mut().insert(WorkScope::default());
        }
    }
}

/// Returns `true` for the span of a request, a command, a job, a scheduled task,
/// a tick, a workflow or a workflow step.
fn is_work_span(metadata: &Metadata<'_>) -> bool {
    WORK_SPANS
        .iter()
        .any(|(target, name)| metadata.target() == *target && metadata.name() == *name)
}

/// Runs `change` on the scope of the innermost work span around the current
/// span. Does not run `change` outside a work span.
fn change_innermost(change: &mut ChangeScope<'_>) {
    with_current_span(|span| {
        for span in span.scope() {
            let extensions = span.extensions();
            if let Some(work) = extensions.get::<WorkScope>() {
                change(&mut work.0.lock().unwrap_or_else(PoisonError::into_inner));

                return;
            }
        }
    });
}

/// Runs `read` on the scope of each work span around the current span, the
/// outermost work span first.
fn read_from_the_root(read: &mut ReadScope<'_>) {
    with_current_span(|span| {
        for span in span.scope().from_root() {
            if let Some(work) = span.extensions().get::<WorkScope>() {
                read(&work.0.lock().unwrap_or_else(PoisonError::into_inner));
            }
        }
    });
}

/// Runs `f` with the registry entry of the current span. Does nothing outside a
/// span, or when the subscriber has no `Registry`.
fn with_current_span<F: FnOnce(SpanRef<'_, Registry>)>(f: F) {
    tracing::Span::current().with_subscriber(|(id, dispatch)| {
        if let Some(span) = dispatch
            .downcast_ref::<Registry>()
            .and_then(|registry| registry.span(id))
        {
            f(span);
        }
    });
}

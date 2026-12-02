//! Finds the registry entry of a `tracing` span.
//!
//! The registry entry of a span gives access to the extensions of the span and
//! to the spans around the span. The request data and the Flare scope of each
//! piece of work are stored in these extensions.

use tracing_subscriber::Registry;
use tracing_subscriber::registry::{LookupSpan as _, SpanRef};

/// Runs `f` with the registry entry of `span`, and returns the result of `f`.
/// Returns `None` when `span` is disabled, or when the subscriber has no
/// `Registry`.
pub(crate) fn with_registry_span<T>(
    span: &tracing::Span,
    f: impl FnOnce(SpanRef<'_, Registry>) -> T,
) -> Option<T> {
    span.with_subscriber(|(id, dispatch)| {
        let registry = dispatch.downcast_ref::<Registry>()?;

        registry.span(id).map(f)
    })
    .flatten()
}

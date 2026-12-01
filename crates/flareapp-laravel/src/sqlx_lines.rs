//! Keeps the statement lines of sqlx out of Flare.
//!
//! sqlx logs every statement on the target `sqlx::query`, at `DEBUG` and at `WARN` for slow
//! statements. These lines quote the SQL with its values. Laravel keeps the lines of libraries out of
//! its own spans for the same reason. The query spans of Laravel already carry the SQL with every
//! literal replaced by `?`, so Flare loses nothing useful.

use tracing::Metadata;

/// The target of the statement lines of sqlx.
const TARGET: &str = "sqlx::query";

/// Returns `true` when the Flare layer can see the span or the event.
///
/// The rule keeps every span, because the Flare layer needs the spans for entry
/// points and request data. The rule drops the events on the target `sqlx::query`.
pub(crate) fn allows(metadata: &Metadata<'_>) -> bool {
    !metadata.is_event() || metadata.target() != TARGET
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tracing::span::Attributes;
    use tracing::{Event, Id, Subscriber};
    use tracing_subscriber::filter::filter_fn;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::{Layer, Registry};

    use super::allows;

    #[derive(Default)]
    struct Counts {
        spans: AtomicUsize,
        events: AtomicUsize,
    }

    struct Counter(Arc<Counts>);

    impl<S: Subscriber> Layer<S> for Counter {
        fn on_new_span(&self, _: &Attributes<'_>, _: &Id, _: Context<'_, S>) {
            self.0.spans.fetch_add(1, Ordering::SeqCst);
        }

        fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {
            self.0.events.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn drops_only_the_events_of_sqlx_query() {
        let counts = Arc::new(Counts::default());
        let subscriber =
            Registry::default().with(Counter(counts.clone()).with_filter(filter_fn(allows)));

        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "sqlx::query", "SELECT * FROM users WHERE name = 'ann'");
            tracing::warn!(target: "sqlx::pool", "pool is full");
            tracing::warn!(target: "app::orders", "order failed");
            tracing::info_span!(target: "sqlx::query", "statement");
        });

        assert_eq!(counts.events.load(Ordering::SeqCst), 2);
        assert_eq!(counts.spans.load(Ordering::SeqCst), 1);
    }
}

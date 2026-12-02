//! Keeps the summary line of each request out of the Flare layer.
//!
//! Laravel logs a summary line when a request ends, like
//! `GET /reset-password/4Fq9 500 3ms`. The line quotes the raw path, so the line
//! can hold the token of a password reset link. The filter of a layer sees the
//! metadata of an event, but not the message. So the Flare layer cannot redact
//! the path, and Flare gets no breadcrumb and no log for the line. The span of
//! the request already has the method, the route and the status.

use tracing::Metadata;

/// The target of the summary line and of the other request lines of Laravel.
const TARGET: &str = "laravel::request";

/// Returns `true` when the Flare layer can see the span or the event.
///
/// The rule drops an event on the target `laravel::request` with the fields
/// `status` and `duration_ms`. Laravel finds the summary line by the same target
/// and fields for its console output. The other request lines of Laravel stay,
/// and the rule keeps every span.
pub(crate) fn allows(metadata: &Metadata<'_>) -> bool {
    let fields = metadata.fields();
    let is_summary = metadata.is_event()
        && metadata.target() == TARGET
        && fields.field("status").is_some()
        && fields.field("duration_ms").is_some();

    !is_summary
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::span::{Attributes, Id};
    use tracing::{Event, Subscriber};
    use tracing_subscriber::filter::filter_fn;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::{Layer, Registry};

    use super::allows;

    /// A layer that records each span and each event that reach the layer. The
    /// layer records the name of a span, and the target and the level of an event.
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl<S: Subscriber> Layer<S> for Recorder {
        fn on_new_span(&self, attributes: &Attributes<'_>, _: &Id, _: Context<'_, S>) {
            let name = attributes.metadata().name();
            self.0.lock().unwrap().push(format!("span {name}"));
        }

        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let metadata = event.metadata();
            let line = format!("{} {}", metadata.target(), metadata.level());
            self.0.lock().unwrap().push(line);
        }
    }

    /// Emits the lines and returns what a filtered layer saw.
    fn seen() -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber =
            Registry::default().with(Recorder(lines.clone()).with_filter(filter_fn(allows)));

        tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!(
                target: "laravel::request",
                "request",
                status = 500,
                duration_ms = 3
            )
            .entered();
            tracing::info!(
                target: "laravel::request",
                status = 500,
                duration_ms = 3,
                "GET /reset/4Fq9 500 3ms"
            );
            tracing::debug!(
                target: "laravel::request",
                status = 200,
                duration_ms = 1,
                "GET /reset/4Fq9 200 1ms"
            );
            tracing::warn!(target: "laravel::request", "data flashed with a redirect was dropped");
            tracing::error!(target: "laravel::request", error = "boom", "the health check failed");
            tracing::info!(target: "my_app", status = 200, duration_ms = 1, "GET /orders");
        });

        lines.lock().unwrap().clone()
    }

    #[test]
    fn drops_the_summary_line_of_a_request() {
        let seen = seen();

        assert!(
            !seen.contains(&"laravel::request INFO".to_owned()),
            "{seen:?}"
        );
        assert!(
            !seen.contains(&"laravel::request DEBUG".to_owned()),
            "{seen:?}"
        );
    }

    #[test]
    fn keeps_the_other_request_lines_and_the_lines_of_the_app() {
        let seen = seen();

        for line in [
            "laravel::request WARN",
            "laravel::request ERROR",
            "my_app INFO",
        ] {
            assert!(seen.contains(&line.to_owned()), "no {line} in {seen:?}");
        }
    }

    #[test]
    fn keeps_the_spans() {
        let seen = seen();

        assert!(seen.contains(&"span request".to_owned()), "{seen:?}");
    }
}

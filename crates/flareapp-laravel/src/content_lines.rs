//! Keeps the content lines of Laravel out of Flare.
//!
//! Some log lines of Laravel show the content of a message. The `log` mailer
//! logs the sender, the recipients, the subject and the body of each email. The
//! `log` SMS sender logs the phone numbers and the text. Such lines can hold a
//! password reset link or a phone number, so Flare must not get them as
//! breadcrumbs or as logs.
//!
//! Laravel applies the same rule to the events on its own spans. The rule here
//! mirrors that rule.

use tracing::Metadata;

/// The fields that show the content of a message.
const CONTENT_FIELDS: [&str; 7] = ["to", "from", "cc", "bcc", "subject", "html", "text"];

/// Returns `true` when the Flare layer can see the span or the event.
///
/// The rule drops an event when the target is `laravel` or starts with
/// `laravel::`, and the event has one of the content fields. The rule keeps
/// every span, because the Flare layer needs the spans for entry points and
/// request data. The events of the app stay, also with a field like `to`.
pub(crate) fn allows(metadata: &Metadata<'_>) -> bool {
    if !metadata.is_event() {
        return true;
    }

    let from_laravel = metadata
        .target()
        .strip_prefix("laravel")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"));
    let has_content = metadata
        .fields()
        .iter()
        .any(|field| CONTENT_FIELDS.contains(&field.name()));

    !(from_laravel && has_content)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::Layer as _;
    use tracing_subscriber::filter::filter_fn;
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::allows;

    /// A layer that records the message of each event and the name of each span
    /// that reaches the layer.
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Recorder {
        fn on_new_span(
            &self,
            attributes: &tracing::span::Attributes<'_>,
            _: &tracing::span::Id,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            self.0
                .lock()
                .unwrap()
                .push(format!("span {}", attributes.metadata().name()));
        }

        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            self.0
                .lock()
                .unwrap()
                .push(format!("event {}", event.metadata().target()));
        }
    }

    /// Emits the lines and returns what a filtered layer saw.
    fn seen() -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry()
            .with(Recorder(lines.clone()).with_filter(filter_fn(allows)));

        tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!("request").entered();
            tracing::info!(target: "laravel::mail", to = "a@example.com", "Mail logged");
            tracing::debug!(target: "laravel::sms", text = "code 1234", "SMS logged");
            tracing::info!(target: "laravel", subject = "Reset", "Mail logged");
            tracing::info!(target: "laravel::queue", "Job started");
            tracing::info!(target: "laravelish::mail", to = "a@example.com", "Other");
            tracing::info!(target: "my_app", to = "a@example.com", "Sent");
        });

        lines.lock().unwrap().clone()
    }

    #[test]
    fn drops_laravel_events_with_content_fields() {
        let seen = seen();

        assert!(
            !seen.contains(&"event laravel::mail".to_owned()),
            "{seen:?}"
        );
        assert!(!seen.contains(&"event laravel::sms".to_owned()), "{seen:?}");
        assert!(!seen.contains(&"event laravel".to_owned()), "{seen:?}");
    }

    #[test]
    fn keeps_spans_and_other_events() {
        let seen = seen();

        assert!(seen.contains(&"span request".to_owned()), "{seen:?}");
        assert!(
            seen.contains(&"event laravel::queue".to_owned()),
            "{seen:?}"
        );
        assert!(
            seen.contains(&"event laravelish::mail".to_owned()),
            "{seen:?}"
        );
        assert!(seen.contains(&"event my_app".to_owned()), "{seen:?}");
    }
}

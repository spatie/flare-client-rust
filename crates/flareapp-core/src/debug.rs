//! Debug output, shown when `Config::debug(true)` is set.
//!
//! Messages are formatted by `tracing-subscriber`, so they look like the logs of
//! an app that uses `tracing`. They go through our own subscriber, not the one of
//! the app: our `tracing` integration would capture each message and send it to
//! Flare, which creates a new message, and so on forever.

use std::fmt;
use std::io;
use std::sync::LazyLock;

use tracing::callsite::{DefaultCallsite, Identifier};
use tracing::field::{FieldSet, Value};
use tracing::metadata::Kind;
use tracing::{Dispatch, Event, Level, Metadata};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

/// The target that debug messages are logged with.
const TARGET: &str = "flareapp";

/// Prints a debug message to stderr when the first argument is `true`.
///
/// The second argument is the level: `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE`.
/// After that, it takes the same arguments as `format!`:
/// `flare_debug!(config.debug, DEBUG, "sent {count} logs")`.
macro_rules! flare_debug {
    ($enabled:expr, $level:ident, $($arg:tt)*) => {
        if $enabled {
            $crate::debug::print(::tracing::Level::$level, format_args!($($arg)*));
        }
    };
}

pub(crate) use flare_debug;

/// Our own subscriber, which writes to stderr. It is never set as the default
/// subscriber, so the app's `tracing` setup doesn't see it. The filter tells
/// `tracing` that it only cares about our own messages.
static STDERR: LazyLock<Dispatch> = LazyLock::new(|| {
    let subscriber = tracing_subscriber::registry()
        .with(Targets::new().with_target(TARGET, Level::TRACE))
        .with(tracing_subscriber::fmt::layer().with_writer(io::stderr));

    Dispatch::new(subscriber)
});

/// Defines the static description of a debug message at one level. `tracing`
/// macros do the same, but they send the event to the default subscriber.
macro_rules! event_metadata {
    ($callsite:ident, $metadata:ident, $level:ident) => {
        static $callsite: DefaultCallsite = DefaultCallsite::new(&$metadata);
        static $metadata: Metadata<'static> = Metadata::new(
            "flareapp debug message",
            TARGET,
            Level::$level,
            None,
            None,
            None,
            FieldSet::new(&["message"], Identifier(&$callsite)),
            Kind::EVENT,
        );
    };
}

event_metadata!(ERROR_CALLSITE, ERROR_EVENT, ERROR);
event_metadata!(WARN_CALLSITE, WARN_EVENT, WARN);
event_metadata!(INFO_CALLSITE, INFO_EVENT, INFO);
event_metadata!(DEBUG_CALLSITE, DEBUG_EVENT, DEBUG);
event_metadata!(TRACE_CALLSITE, TRACE_EVENT, TRACE);

/// Writes one debug message to stderr.
pub(crate) fn print(level: Level, message: fmt::Arguments<'_>) {
    write(&STDERR, level, message);
}

/// Sends `message` straight to the `output` subscriber.
///
/// We don't switch the default subscriber for this, because `tracing` panics
/// when that happens inside another subscriber, for example when the app logs
/// an event and our queue is full.
fn write(output: &Dispatch, level: Level, message: fmt::Arguments<'_>) {
    let metadata = match level {
        Level::ERROR => &ERROR_EVENT,
        Level::WARN => &WARN_EVENT,
        Level::INFO => &INFO_EVENT,
        Level::DEBUG => &DEBUG_EVENT,
        Level::TRACE => &TRACE_EVENT,
    };

    let fields = metadata.fields();
    let Some(field) = fields.field("message") else {
        return;
    };
    let values = [(&field, Some(&message as &dyn Value))];

    output.event(&Event::new(metadata, &fields.value_set(&values)));
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing::Subscriber;
    use tracing_subscriber::layer::Context;
    use tracing_subscriber::{Layer, fmt::MakeWriter};

    use super::*;

    /// Collects everything that is written to it.
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Buffer {
        fn text(&self) -> String {
            let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);

            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            buffer.extend_from_slice(bytes);

            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Buffer {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn output(buffer: &Buffer) -> Dispatch {
        let subscriber = tracing_subscriber::registry()
            .with(Targets::new().with_target(TARGET, Level::TRACE))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(buffer.clone())
                    .with_ansi(false),
            );

        Dispatch::new(subscriber)
    }

    #[test]
    fn messages_are_formatted_like_tracing_logs() {
        let buffer = Buffer::default();

        write(&output(&buffer), Level::WARN, format_args!("queue full"));

        let text = buffer.text();
        assert!(text.ends_with("Z  WARN flareapp: queue full\n"), "{text}");
    }

    /// Writes a debug message every time the app logs an event.
    struct WritesDebugMessages(Dispatch);

    impl<S: Subscriber> Layer<S> for WritesDebugMessages {
        fn on_event(&self, _event: &Event<'_>, _context: Context<'_, S>) {
            write(&self.0, Level::WARN, format_args!("queue full"));
        }
    }

    #[test]
    fn messages_from_inside_a_subscriber_are_written() {
        let buffer = Buffer::default();
        let app = tracing_subscriber::registry().with(WritesDebugMessages(output(&buffer)));

        tracing::subscriber::with_default(app, || tracing::info!("checkout started"));

        let text = buffer.text();
        assert!(text.ends_with("Z  WARN flareapp: queue full\n"), "{text}");
    }
}

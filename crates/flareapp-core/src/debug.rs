//! Debug output, shown when `Config::debug(true)` is set.
//!
//! Messages go straight to stderr. Logging them through `tracing` or `log` would
//! not work: our own `tracing` integration would capture each message and send it
//! to Flare, which creates a new message, and so on forever.

use std::fmt;

/// Prints a debug message to stderr when the first argument is `true`.
///
/// After the first argument, it takes the same arguments as `format!`:
/// `flare_debug!(config.debug, "sent {count} logs")`.
macro_rules! flare_debug {
    ($enabled:expr, $($arg:tt)*) => {
        if $enabled {
            $crate::debug::print(format_args!($($arg)*));
        }
    };
}

pub(crate) use flare_debug;

#[expect(
    clippy::print_stderr,
    reason = "the only place the client writes output"
)]
/// Writes one debug message to stderr, with a `[flare]` prefix.
pub(crate) fn print(message: fmt::Arguments<'_>) {
    eprintln!("[flare] {message}");
}

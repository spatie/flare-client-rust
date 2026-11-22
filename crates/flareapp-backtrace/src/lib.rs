//! Captures stack traces for Flare reports.
//!
//! [`capture`] only records the raw addresses of the stack, which takes
//! microseconds. [`from_std_backtrace`] reads a stack trace that Rust's standard
//! library captured, like the one in an `anyhow::Error`. The worker thread later
//! turns them into function names, files and lines, and decides which frames are
//! your code. Optimized builds can lose the frame of the place where the report
//! was made, like the body of an `async fn`, so the stack trace gets that frame
//! back on top when it is missing.
//!
//! [`capture`] also keeps the addresses and lists the binaries and libraries they
//! are in, so Flare can resolve them with an uploaded debug file. An app can then
//! ship a stripped binary.
//!
//! Without an uploaded debug file, release builds need debug info for files, lines
//! and full function names:
//!
//! ```toml
//! [profile.release]
//! debug = "limited"
//! ```
//!
//! Without it, frames still have function names. With `"line-tables-only"`,
//! frames have files and lines, but function names lose their module, like
//! `create` instead of `my_app::orders::OrderService::create`.

mod debug_images;
mod frames;
mod native;
mod text;

#[cfg(test)]
mod test_support;

use std::env;

use flareapp_core::Client;

use crate::frames::FrameBuilder;

pub use debug_images::debug_images;
pub use native::Backtrace;
pub use text::{TextBacktrace, has_source_locations};

/// Captures the stack trace of the current thread.
///
/// Uses the client's settings to decide later which frames are application code.
///
/// # Examples
///
/// ```no_run
/// use std::panic::Location;
///
/// use flareapp_core::Report;
///
/// if let Some(client) = flareapp_core::current() {
///     let mut report = Report::new("PaymentFailed", "card declined", Location::caller());
///     report.set_frames(flareapp_backtrace::capture(&client));
///     client.send_report(report);
/// }
/// ```
pub fn capture(client: &Client) -> Backtrace {
    Backtrace {
        inner: backtrace::Backtrace::new_unresolved(),
        frame_builder: FrameBuilder::new(client.app_crates()),
        in_panic_hook: false,
    }
}

/// Captures the stack trace of the current thread in a panic hook.
///
/// The stack trace starts at the code that panicked. Everything above it goes: the
/// panic machinery of the standard library, and the panic hooks. This includes the
/// hooks that wrap the Flare hook, like the ones of `color-eyre` or of the app
/// itself. Flare groups errors by their first application frame, so a hook on top
/// would put every panic in one group.
pub fn capture_panic(client: &Client) -> Backtrace {
    Backtrace {
        in_panic_hook: true,
        ..capture(client)
    }
}

/// Reads a stack trace that Rust's standard library printed, like
/// `std::backtrace::Backtrace::to_string()`. Lines that don't fit the format are
/// skipped.
///
/// Call it right after printing, on the same thread: relative paths in the text
/// are read from the working folder at that moment.
pub fn from_std_backtrace(text: String, client: &Client) -> TextBacktrace {
    TextBacktrace {
        text,
        current_dir: env::current_dir().ok(),
        frame_builder: FrameBuilder::new(client.app_crates()),
    }
}

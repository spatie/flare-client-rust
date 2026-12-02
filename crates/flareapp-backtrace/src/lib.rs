//! Captures stack traces for Flare reports.
//!
//! [`capture`] records only the raw addresses of the stack, which takes
//! microseconds. [`from_std_backtrace`] reads a stack trace that the standard
//! library captured, like the stack trace in an `anyhow::Error`.
//!
//! Later, the worker thread resolves both kinds of stack trace. The worker thread
//! finds the function, file and line of each frame, and marks the frames that are
//! application code.
//!
//! Optimized builds can lose the frame where the app made the report, like the
//! body of an `async fn`. When a [`capture`] lost that frame, the worker thread
//! puts the frame back on top.
//!
//! A [`capture`] also sends the address of each frame, and lists the binaries and
//! libraries that hold those addresses. With an uploaded debug file, Flare
//! resolves the addresses itself, so an app can ship a stripped binary. A stack
//! trace from [`from_std_backtrace`] sends the same data, when the standard
//! library printed the stack trace in the full format of `{:#}`.
//!
//! Without an uploaded debug file, release builds need debug info for files, lines
//! and full function names:
//!
//! ```toml
//! [profile.release]
//! debug = "limited"
//! ```
//!
//! Without debug info, frames still have function names. With
//! `"line-tables-only"`, frames have files and lines, but function names lose
//! their module, like `create` instead of `my_app::orders::OrderService::create`.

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
pub use text::TextBacktrace;
#[expect(
    deprecated,
    reason = "the function stays public until the next breaking release"
)]
pub use text::has_source_locations;

/// Captures the stack trace of the current thread.
///
/// The worker thread later uses the settings of `client` to decide which frames
/// are application code.
///
/// After a panic inside the `backtrace` crate, this function returns an empty
/// stack trace, because the `backtrace` crate then panics on each capture. The
/// report then has the report location as its only frame.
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
    let inner = if native::backtrace_panicked() {
        backtrace::Backtrace::from(Vec::new())
    } else {
        backtrace::Backtrace::new_unresolved()
    };

    Backtrace {
        inner,
        frame_builder: FrameBuilder::new(client.app_crates()),
        in_panic_hook: false,
    }
}

/// Captures the stack trace of the current thread in a panic hook.
///
/// The stack trace starts at the code that panicked. The worker thread removes
/// every frame above that code: the panic machinery of the standard library, and
/// the panic hooks. This includes the hooks that wrap the Flare hook, like the
/// hook of `color-eyre` or a hook of the app itself.
///
/// Flare groups errors by their first application frame. A hook on top of the
/// stack trace puts every panic in one group.
pub fn capture_panic(client: &Client) -> Backtrace {
    Backtrace {
        in_panic_hook: true,
        ..capture(client)
    }
}

/// Returns a stack trace from the text that the standard library printed, like
/// the output of `format!("{backtrace:#}")` for a `std::backtrace::Backtrace`. The
/// worker thread reads the text later, and skips the lines that do not fit the
/// format.
///
/// Use the full format of `{:#}`. The full format has the address of each frame,
/// so Flare can resolve the frames with an uploaded debug file, also for a stripped
/// binary. The short format of `to_string()` has no addresses.
///
/// Call this function right after you format the stack trace, before the app
/// changes its working folder. The function stores the working folder of the
/// process now. Later, the worker thread uses that folder to turn relative paths
/// like `./src/main.rs` into full paths.
///
/// # Examples
///
/// ```no_run
/// use std::backtrace::Backtrace;
/// use std::panic::Location;
///
/// use flareapp_core::Report;
///
/// if let Some(client) = flareapp_core::current() {
///     let backtrace = Backtrace::force_capture();
///     let mut report = Report::new("ImportFailed", "the file is empty", Location::caller());
///     report.set_frames(flareapp_backtrace::from_std_backtrace(
///         format!("{backtrace:#}"),
///         &client,
///     ));
///     client.send_report(report);
/// }
/// ```
pub fn from_std_backtrace(text: String, client: &Client) -> TextBacktrace {
    TextBacktrace {
        text,
        current_dir: env::current_dir().ok(),
        frame_builder: FrameBuilder::new(client.app_crates()),
    }
}

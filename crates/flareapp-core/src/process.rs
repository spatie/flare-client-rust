//! The command line this process was started with.

use std::env;
use std::sync::OnceLock;

/// Returns the arguments this process was started with, starting with the
/// program.
///
/// Arguments that aren't valid UTF-8 are converted with replacement characters.
/// `env::args()` would panic on them, and Flare must never crash the app.
pub fn command_args() -> &'static [String] {
    static ARGS: OnceLock<Vec<String>> = OnceLock::new();
    ARGS.get_or_init(|| {
        env::args_os()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    })
}

/// Returns the command line of this process: the arguments joined by spaces.
pub fn command_line() -> &'static str {
    static LINE: OnceLock<String> = OnceLock::new();
    LINE.get_or_init(|| command_args().join(" "))
}

use std::fmt;

/// How serious a message or glow is. These are the levels Flare knows, the same as
/// the PSR-3 log levels in PHP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Detailed information for debugging.
    Debug,
    /// Normal events, like a user logging in.
    Info,
    /// Normal but noteworthy events.
    Notice,
    /// Something unexpected that the application can handle.
    Warning,
    /// An error that made an operation fail.
    Error,
    /// A critical problem, like a part of the application that is down.
    Critical,
    /// Someone must act right away.
    Alert,
    /// The application is unusable.
    Emergency,
}

impl Level {
    /// Returns the name Flare uses, like `warning`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Critical => "critical",
            Self::Alert => "alert",
            Self::Emergency => "emergency",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

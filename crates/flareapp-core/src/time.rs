//! Adds a duration to an `Instant` without overflow.

use std::time::{Duration, Instant};

const MAX_WAIT: Duration = Duration::from_hours(1);

/// Returns `instant + duration`. A duration longer than one hour counts as one
/// hour, so the sum can never overflow.
pub(crate) fn later(instant: Instant, duration: Duration) -> Instant {
    instant
        .checked_add(duration.min(MAX_WAIT))
        .unwrap_or(instant)
}

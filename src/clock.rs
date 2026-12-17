//! Real clocks for the daemon; the state machine only ever sees their readings (SCR-41).

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::scrobble::{Mono, Wall};

static ORIGIN: OnceLock<Instant> = OnceLock::new();

/// Monotonic milliseconds since the first call. `Instant` does not advance while the Mac
/// sleeps (SCR-42).
pub fn mono_now() -> Mono {
    ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as Mono
}

/// Wall-clock milliseconds since the Unix epoch.
pub fn wall_now() -> Wall {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Wall)
}

//! Time source and timestamp conversions.
//!
//! Wall-clock columns are Unix milliseconds (UTC); file timestamps are Unix
//! nanoseconds. The store reads time through a [`Clock`] so lease expiry and
//! retry backoff can be tested deterministically.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use trantor_domain::Timestamp;

/// Source of "now" in Unix milliseconds.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> i64 + Send + Sync>);

impl Clock {
    /// The system clock.
    #[must_use]
    pub fn system() -> Self {
        Self(Arc::new(system_now_ms))
    }

    /// A manually advanced clock for tests.
    #[must_use]
    pub fn manual(start_ms: i64) -> (Self, ManualClock) {
        let handle = ManualClock(Arc::new(AtomicI64::new(start_ms)));
        let reader = handle.clone();
        (Self(Arc::new(move || reader.now_ms())), handle)
    }

    #[must_use]
    pub fn now_ms(&self) -> i64 {
        (self.0)()
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::system()
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Clock").field(&self.now_ms()).finish()
    }
}

/// Handle that controls a [`Clock::manual`] clock.
#[derive(Debug, Clone)]
pub struct ManualClock(Arc<AtomicI64>);

impl ManualClock {
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    pub fn advance(&self, by: std::time::Duration) {
        self.0.fetch_add(duration_ms(by), Ordering::SeqCst);
    }
}

pub(crate) fn system_now_ms() -> i64 {
    ns_to_ms(time::OffsetDateTime::now_utc().unix_timestamp_nanos())
}

fn ns_to_ms(ns: i128) -> i64 {
    i64::try_from(ns / 1_000_000).unwrap_or(i64::MAX)
}

pub(crate) fn duration_ms(d: std::time::Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

pub(crate) fn ms_to_timestamp(ms: i64) -> Option<Timestamp> {
    Timestamp::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok()
}

pub(crate) fn timestamp_to_ns(t: Timestamp) -> i64 {
    // i64 nanoseconds covers years 1677..2262; clamp anything outside.
    let ns = t.unix_timestamp_nanos();
    i64::try_from(ns).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX })
}

pub(crate) fn ns_to_timestamp(ns: i64) -> Option<Timestamp> {
    Timestamp::from_unix_timestamp_nanos(i128::from(ns)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn nanosecond_round_trip() {
        let t = datetime!(2026-03-14 09:26:53.123456789 UTC);
        assert_eq!(ns_to_timestamp(timestamp_to_ns(t)), Some(t));
    }

    #[test]
    fn manual_clock_advances() {
        let (clock, handle) = Clock::manual(1_000);
        handle.advance(std::time::Duration::from_secs(2));
        assert_eq!(clock.now_ms(), 3_000);
    }
}

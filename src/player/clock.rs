//! What time it is in the file.

use std::time::{Duration, Instant};

/// Runs with the system clock, and is set right by the sound.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    time: i64,
    /// When it showed `time`, or `None` while it stands still.
    since: Option<Instant>,
}

impl Clock {
    /// A clock that stands still.
    pub fn stopped_at(time: i64) -> Clock {
        Clock { time, since: None }
    }

    pub fn is_running(&self) -> bool {
        self.since.is_some()
    }

    /// The time in nanoseconds at some moment.
    pub fn at(&self, now: Instant) -> i64 {
        let Some(since) = self.since else {
            return self.time;
        };
        let nanos = |duration: Duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX);
        match now.checked_duration_since(since) {
            Some(later) => self.time.saturating_add(nanos(later)),
            None => self.time.saturating_sub(nanos(since.duration_since(now))),
        }
    }

    pub fn start(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    pub fn stop(&mut self, now: Instant) {
        *self = Clock::stopped_at(self.at(now));
    }

    /// Goes forward or back a little, or jumps, without stopping.
    pub fn shift(&mut self, by: i64) {
        self.time = self.time.saturating_add(by);
    }
}

//! Time as the control loops see it, so tests can move it by hand.

use std::time::{Duration, Instant};

pub trait Clock: Send + Sync {
    /// Time since some fixed moment. Never goes back, and keeps counting while the PC sleeps, so a reading taken before
    /// a sleep is old after it.
    fn now(&self) -> Duration;
}

pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

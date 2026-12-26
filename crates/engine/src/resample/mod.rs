//! Sample-rate conversion, and keeping two device clocks together.

mod bus;
mod drift;
pub(crate) mod sinc;

pub(crate) use bus::Bus;
pub(crate) use drift::{DriftConverter, DriftCounters};

use std::time::Instant;

/// Nanoseconds from some fixed moment. Never goes back.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> u64;
}

pub(crate) struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        self.0.elapsed().as_nanos() as u64
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::Clock;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    pub struct VirtualClock(AtomicU64);

    impl VirtualClock {
        pub fn set(&self, seconds: f64) {
            self.0.store((seconds * 1e9) as u64, Ordering::Relaxed);
        }
    }

    impl Clock for VirtualClock {
        fn now(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
    }
}

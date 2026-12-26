//! A thread that is waited for, but not for ever.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Windows can keep a thread waiting for minutes (a stuck service, a sleeping drive). Closing the app must not.
const PATIENCE: Duration = Duration::from_secs(3);

pub(crate) struct Worker(Option<JoinHandle<()>>);

impl Worker {
    pub(crate) fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> Self {
        Self(std::thread::Builder::new().name(name.into()).spawn(run).ok())
    }

    /// Call after telling the thread to stop. One that is stuck is left behind.
    pub(crate) fn finish(&mut self) {
        let Some(thread) = self.0.take() else { return };
        let end = Instant::now() + PATIENCE;
        while !thread.is_finished() {
            if Instant::now() >= end {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = thread.join();
    }
}

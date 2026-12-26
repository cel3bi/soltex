//! Work that would hold up the window runs on another thread; the page picks up the result when it is ready.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::app::App;
use crate::hub::Event;

pub struct Job<T>(Option<Receiver<T>>);

impl<T> Default for Job<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Send + 'static> Job<T> {
    /// Starts `work`, replacing (not stopping) one that is still running: its result is dropped.
    pub fn start(&mut self, app: &App, work: impl FnOnce() -> T + Send + 'static) {
        let (sender, receiver) = channel();
        let hub = std::sync::Arc::clone(&app.hub);
        let run = move || {
            // A panic already wrote its report; the page sees the job end without a result.
            if let Ok(result) = catch_unwind(AssertUnwindSafe(work)) {
                let _ = sender.send(result);
            }
            hub.send(Event::Refresh);
        };
        self.0 = std::thread::Builder::new().name("job".to_owned()).spawn(run).ok().map(|_| receiver);
    }

    pub fn running(&self) -> bool {
        self.0.is_some()
    }

    /// The result, once.
    pub fn take(&mut self) -> Option<T> {
        match self.0.as_ref()?.try_recv() {
            Ok(result) => {
                self.0 = None;
                Some(result)
            }
            Err(TryRecvError::Disconnected) => {
                self.0 = None;
                None
            }
            Err(TryRecvError::Empty) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn wait<T: Send + 'static>(job: &mut Job<T>) -> Option<T> {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            let result = job.take();
            if result.is_some() || !job.running() {
                return result;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the job did not end");
    }

    #[test]
    fn gives_its_result_once_and_ends_after_a_panic() {
        let folder = std::env::temp_dir().join(format!("soltex-job-{}", std::process::id()));
        let app = App::new(Arc::new(Hub::new().unwrap()), folder, true);
        let mut job = Job::default();
        job.start(&app, || 7);
        assert!(job.running());
        assert_eq!(wait(&mut job), Some(7));
        assert!(!job.running() && job.take().is_none());
        job.start(&app, || panic!("expected in this test"));
        assert_eq!(wait(&mut job), None);
        assert!(!job.running());
    }
}

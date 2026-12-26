//! Threads that are there before they're needed. Windows doesn't let a new one get going while a library is being loaded, and a graphics
//! or camera driver on a busy PC can take many seconds over that. The PIN has to be checked all the same.

use std::collections::VecDeque;
use std::io;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::win::guarded;

type Work = Box<dyn FnOnce() + Send>;

/// Enough for all that begins with a countdown, and for the right PIN on top of that.
const ENOUGH: usize = 8;

static CREW: Crew = Crew { state: Mutex::new(State { waiting: VecDeque::new(), there: 0, idle: 0, keep: 0 }), changed: Condvar::new() };

struct Crew {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    waiting: VecDeque<Work>,
    /// Threads that haven't taken anything on, whether they've got going or not.
    there: usize,
    /// The ones of those that have.
    idle: usize,
    /// So many are to be there at all times.
    keep: usize,
}

/// From now on some are always there. The lock asks for that before it loads anything.
pub(crate) fn stand_by() {
    CREW.keep(ENOUGH);
}

/// Waits until they are, but not forever: what comes next may keep any others from getting going.
pub(crate) fn wait_until_there(limit: Duration) {
    CREW.wait_until_there(limit);
}

/// Does this on a thread of its own, and never waits for that. An error means that it won't be done.
pub(crate) fn call(work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    CREW.call(Box::new(work))
}

impl Crew {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(&'static self, number: usize) {
        self.state().keep = number;
        while self.state().there < number && self.another().is_ok() {}
    }

    fn wait_until_there(&self, limit: Duration) {
        let end = Instant::now() + limit;
        let mut state = self.state();
        while state.idle < state.keep.min(state.there) && Instant::now() < end {
            let left = end.saturating_duration_since(Instant::now());
            state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn call(&'static self, work: Work) -> io::Result<()> {
        let short = {
            let mut state = self.state();
            state.waiting.push_back(work);
            state.there < state.waiting.len()
        };
        self.changed.notify_all();
        if short && let Err(error) = self.another() {
            self.state().waiting.pop_back();
            return Err(error);
        }
        Ok(())
    }

    fn another(&'static self) -> io::Result<()> {
        self.state().there += 1;
        let started = std::thread::Builder::new().name("Vigil work".into()).spawn(|| self.work());
        if started.is_err() {
            self.state().there -= 1;
        }
        started.map(drop)
    }

    /// What each of them does: one thing, and then it's gone, with whatever that left behind on the thread.
    fn work(&'static self) {
        let mut state = self.state();
        state.idle += 1;
        self.changed.notify_all();
        let work = loop {
            if let Some(work) = state.waiting.pop_front() {
                break work;
            }
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        };
        state.idle -= 1;
        state.there -= 1;
        let short = state.there < state.keep;
        drop(state);
        if short {
            let _ = self.another();
        }
        guarded((), work);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn crew() -> &'static Crew {
        let state = State { waiting: VecDeque::new(), there: 0, idle: 0, keep: 0 };
        Box::leak(Box::new(Crew { state: Mutex::new(state), changed: Condvar::new() }))
    }

    const SOON: Duration = Duration::from_secs(20);

    #[test]
    fn everything_gets_done_at_once_however_much_there_is() {
        for keep in [0, 3] {
            let crew = crew();
            crew.keep(keep);
            crew.wait_until_there(SOON);
            assert_eq!(crew.state().idle, keep);
            // Each of them waits for the last one, so they all have to be going at the same time.
            let gate = std::sync::Arc::new(std::sync::Barrier::new(10));
            let (done, is_done) = channel();
            for number in 0..10 {
                let (gate, done) = (gate.clone(), done.clone());
                crew.call(Box::new(move || {
                    gate.wait();
                    done.send(number).unwrap();
                }))
                .unwrap();
            }
            let mut all: Vec<i32> = (0..10).map(|_| is_done.recv_timeout(SOON).unwrap()).collect();
            all.sort_unstable();
            assert_eq!(all, (0..10).collect::<Vec<_>>());
            crew.wait_until_there(SOON);
            let state = crew.state();
            assert_eq!((state.there, state.idle), (keep, keep), "as many as before");
        }
    }

    #[test]
    fn one_that_goes_wrong_takes_nobody_with_it() {
        let crew = crew();
        crew.keep(1);
        crew.call(Box::new(|| panic!("on purpose"))).unwrap();
        let (done, is_done) = channel();
        crew.call(Box::new(move || done.send(()).unwrap())).unwrap();
        is_done.recv_timeout(SOON).unwrap();
    }
}

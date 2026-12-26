//! The queue between callers that must never wait and the one thread that owns the audio objects.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// Called from a service's own thread after its snapshot changed or a request finished.
pub type Changed = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The answer to a request. Dropping it doesn't cancel the request.
pub struct Pending<T>(Box<dyn Answer<T> + Send>);

trait Answer<T> {
    fn try_take(&mut self) -> Option<Result<T>>;
    fn wait(self: Box<Self>) -> Result<T>;
}

impl<T: Send> Answer<T> for Receiver<Result<T>> {
    fn try_take(&mut self) -> Option<Result<T>> {
        match self.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(closed())),
        }
    }

    fn wait(self: Box<Self>) -> Result<T> {
        self.recv().unwrap_or_else(|_| Err(closed()))
    }
}

struct Mapped<T, F> {
    inner: Pending<T>,
    /// Taken with the answer.
    map: Option<F>,
}

impl<T, U, F: FnOnce(Result<T>) -> Result<U>> Answer<U> for Mapped<T, F> {
    fn try_take(&mut self) -> Option<Result<U>> {
        let answer = self.inner.try_take()?;
        Some(self.map.take().map_or_else(|| Err(closed()), |map| map(answer)))
    }

    fn wait(self: Box<Self>) -> Result<U> {
        let answer = self.inner.wait();
        self.map.map_or_else(|| Err(closed()), |map| map(answer))
    }
}

impl<T: Send + 'static> Pending<T> {
    /// The same answer in another form.
    pub(crate) fn map<U>(self, map: impl FnOnce(Result<T>) -> Result<U> + Send + 'static) -> Pending<U> {
        Pending(Box::new(Mapped { inner: self, map: Some(map) }))
    }

    pub(crate) fn ready(answer: Result<T>) -> Self {
        let (reply, pending) = reply();
        reply.send(answer);
        pending
    }
}

impl<T> Pending<T> {
    /// The answer once it is there, given out one time. Never waits.
    pub fn try_take(&mut self) -> Option<Result<T>> {
        self.0.try_take()
    }

    /// Waits for the answer. Slow: call from a worker thread.
    pub fn wait(self) -> Result<T> {
        self.0.wait()
    }
}

fn closed() -> Error {
    Error::new("Audio is closing, so nothing was changed.")
}

pub(crate) struct Reply<T>(SyncSender<Result<T>>);

impl<T> Reply<T> {
    pub fn send(self, answer: Result<T>) {
        // Nobody listening any more is fine: the request was still carried out.
        let _ = self.0.try_send(answer);
    }
}

pub(crate) fn reply<T: Send + 'static>() -> (Reply<T>, Pending<T>) {
    let (sender, answer) = sync_channel(1);
    (Reply(sender), Pending(Box::new(answer)))
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) enum Next<C> {
    Command(C),
    /// Something else asked for attention: a Windows notification or a view that started watching.
    Nudged,
    TimedOut,
    Closed,
}

pub(crate) struct Queue<C> {
    state: Mutex<State<C>>,
    wake: Condvar,
    limit: usize,
}

struct State<C> {
    commands: VecDeque<C>,
    nudged: bool,
    closed: bool,
}

impl<C> Queue<C> {
    pub fn new(limit: usize) -> Self {
        Self { state: Mutex::new(State { commands: VecDeque::new(), nudged: false, closed: false }), wake: Condvar::new(), limit }
    }

    /// Adds a command, or gives it back when the queue is full or closed.
    pub fn push(&self, command: C) -> std::result::Result<(), C> {
        self.push_over(command, |_, _| false).map(|_| ())
    }

    /// Adds a command. The newest queued one is replaced and returned when `same` says the new one makes it pointless
    /// (a slider being dragged); only the newest, so the order of different changes stays as asked.
    pub fn push_over(&self, command: C, same: impl Fn(&C, &C) -> bool) -> std::result::Result<Option<C>, C> {
        let mut state = lock(&self.state);
        if state.closed {
            return Err(command);
        }
        if let Some(last) = state.commands.back_mut()
            && same(last, &command)
        {
            return Ok(Some(std::mem::replace(last, command)));
        }
        if state.commands.len() >= self.limit {
            return Err(command);
        }
        state.commands.push_back(command);
        drop(state);
        self.wake.notify_one();
        Ok(None)
    }

    pub fn nudge(&self) {
        let mut state = lock(&self.state);
        if !state.nudged {
            state.nudged = true;
            drop(state);
            self.wake.notify_one();
        }
    }

    /// The next command, or why there is none after `wait` (`None` waits for as long as it takes).
    pub fn next(&self, wait: Option<Duration>) -> Next<C> {
        let deadline = wait.map(|wait| Instant::now() + wait);
        let mut state = lock(&self.state);
        loop {
            if let Some(command) = state.commands.pop_front() {
                return Next::Command(command);
            }
            if state.closed {
                return Next::Closed;
            }
            if std::mem::take(&mut state.nudged) {
                return Next::Nudged;
            }
            state = match deadline {
                None => self.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Next::TimedOut;
                    }
                    self.wake.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }

    /// Refuses new commands. Those already queued are still carried out, or dropped with `forget`.
    pub fn close(&self, forget: bool) {
        let mut state = lock(&self.state);
        state.closed = true;
        let dropped = if forget { std::mem::take(&mut state.commands) } else { VecDeque::new() };
        drop(state);
        drop(dropped);
        self.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_value_replaces_the_queued_one_but_never_jumps_the_queue() {
        let queue = Queue::new(3);
        let same = |a: &(char, i32), b: &(char, i32)| a.0 == b.0;
        assert!(queue.push_over(('v', 1), same).unwrap().is_none());
        assert_eq!(queue.push_over(('v', 2), same).unwrap(), Some(('v', 1)));
        queue.push_over(('m', 1), same).unwrap();
        assert!(queue.push_over(('v', 3), same).unwrap().is_none());
        assert_eq!(queue.push(('x', 1)), Err(('x', 1)), "a full queue refuses");
        let mut seen = Vec::new();
        while let Next::Command(command) = queue.next(Some(Duration::ZERO)) {
            seen.push(command);
        }
        assert_eq!(seen, [('v', 2), ('m', 1), ('v', 3)]);
    }

    #[test]
    fn closing_finishes_queued_work_and_refuses_more() {
        let queue = Queue::new(4);
        queue.push(1).unwrap();
        queue.nudge();
        queue.close(false);
        assert_eq!(queue.push(2), Err(2));
        assert!(matches!(queue.next(None), Next::Command(1)));
        assert!(matches!(queue.next(None), Next::Closed));
    }

    #[test]
    fn an_unanswered_request_says_so() {
        let (reply, pending) = reply::<()>();
        drop(reply);
        assert!(pending.wait().is_err());
        let mut ready = Pending::ready(Ok(3));
        assert_eq!(ready.try_take(), Some(Ok(3)));
        assert!(ready.try_take().is_some_and(|again| again.is_err()), "an answer is given once");
    }

    #[test]
    fn an_answer_can_change_its_form_on_the_way() {
        let (reply, pending) = reply::<i32>();
        let mut text = pending.map(|answer| answer.map(|number| format!("{number}!")));
        assert_eq!(text.try_take(), None);
        reply.send(Ok(5));
        assert_eq!(text.wait(), Ok("5!".to_owned()));
    }
}

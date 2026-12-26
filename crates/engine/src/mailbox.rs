use std::sync::{Mutex, MutexGuard, TryLockError};

/// How many used-up values may wait to be freed. One goes in for every value that came out, so this is never reached
/// while the owner keeps collecting; if it is, the audio thread holds on to its own until there is room.
const ROOM: usize = 8;

/// Hands new values to an audio thread and takes the used ones back, so that the audio thread neither allocates, frees
/// nor waits. The lock is only ever tried: an audio thread that finds it taken carries on and looks again at its next
/// block, and since nobody sleeps on it, releasing it never enters the system.
pub(crate) struct Mailbox<T> {
    slots: Mutex<Slots<T>>,
}

struct Slots<T> {
    newest: Option<Box<T>>,
    used: Vec<Box<T>>,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self { slots: Mutex::new(Slots { newest: None, used: Vec::with_capacity(ROOM) }) }
    }
}

/// The audio thread's own pile of used values.
pub(crate) struct Used<T>(Vec<Box<T>>);

impl<T> Default for Used<T> {
    fn default() -> Self {
        Self(Vec::with_capacity(ROOM))
    }
}

impl<T> Used<T> {
    pub fn put(&mut self, value: Box<T>) {
        // Never more than two per value collected, and none is collected before the pile is empty.
        debug_assert!(self.0.len() < ROOM);
        self.0.push(value);
    }
}

impl<T> Mailbox<T> {
    fn slots(&self) -> Option<MutexGuard<'_, Slots<T>>> {
        match self.slots.try_lock() {
            Ok(slots) => Some(slots),
            Err(TryLockError::Poisoned(slots)) => Some(slots.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Control side: replaces a value that was not collected yet, and frees what the audio thread is done with.
    pub fn post(&self, value: Box<T>) {
        let fresh = Vec::with_capacity(ROOM);
        let mut slots = loop {
            match self.slots() {
                Some(slots) => break slots,
                None => std::thread::yield_now(),
            }
        };
        let replaced = slots.newest.replace(value);
        let used = std::mem::replace(&mut slots.used, fresh);
        drop(slots);
        drop((replaced, used));
    }

    /// Audio side: gives back used values and returns the newest one, if there is one.
    pub fn collect(&self, used: &mut Used<T>) -> Option<Box<T>> {
        let mut slots = self.slots()?;
        while slots.used.len() < ROOM
            && let Some(value) = used.0.pop()
        {
            slots.used.push(value);
        }
        if used.0.is_empty() { slots.newest.take() } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn the_newest_value_arrives_and_every_value_is_freed_on_the_control_side() {
        let mailbox = Arc::new(Mailbox::default());
        let value = Arc::new(());
        let audio = {
            let mailbox = mailbox.clone();
            std::thread::spawn(move || {
                let (mut used, mut last) = (Used::default(), 0);
                while last < 2000 {
                    if let Some(next) = mailbox.collect(&mut used) {
                        let next: Box<(u32, Arc<()>)> = next;
                        assert!(next.0 > last, "a value came twice or out of order");
                        last = next.0;
                        used.put(next);
                    }
                }
                while !used.0.is_empty() {
                    mailbox.collect(&mut used);
                }
            })
        };
        for number in 1..=2000 {
            mailbox.post(Box::new((number, value.clone())));
        }
        audio.join().unwrap();
        mailbox.post(Box::new((2001, value.clone())));
        assert_eq!(Arc::strong_count(&value), 2, "only the last one is left");
    }
}

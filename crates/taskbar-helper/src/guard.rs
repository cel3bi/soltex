//! Keeps a fault in this DLL from becoming a fault in Explorer.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::log::log;

/// After this many panics something is wrong that will not go away, so nothing is tried any more.
const MOST: u32 = 8;
static FAULTS: AtomicU32 = AtomicU32::new(0);

/// Whether this DLL does nothing any more.
pub fn given_up() -> bool {
    FAULTS.load(Ordering::Relaxed) >= MOST
}

/// Runs `work` for a caller that must never see a panic; `otherwise` is the answer then.
pub fn guarded<T>(otherwise: T, work: impl FnOnce() -> T) -> T {
    if given_up() {
        return otherwise;
    }
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(value) => value,
        Err(panic) => {
            FAULTS.fetch_add(1, Ordering::Relaxed);
            std::mem::forget(panic); // dropping it could panic again
            otherwise
        }
    }
}

/// Writes panics of this DLL to its log instead of the process's error output.
pub fn log_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::panic::set_hook(Box::new(|panic| log!("fault: {panic}"))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_an_answer_and_too_many_end_the_work() {
        assert_eq!(guarded(1, || 2), 2);
        for _ in 0..MOST {
            assert_eq!(guarded(1, || panic!("test")), 1);
        }
        assert_eq!(guarded(1, || 2), 1, "nothing runs any more");
        FAULTS.store(0, Ordering::Relaxed);
    }
}

//! The lock's side of the cover program: black windows above everything Windows draws over ordinary programs, like Alt+Tab, Start
//! and the taskbar. Sign-in setup installs it. Without it Vigil works too, and those can show on the monitors while someone uses
//! the PC over RustDesk.
//!
//! The two talk through [`Shared`], a piece of memory the lock makes.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::clock::tick_ms;
use crate::displays::Area;
use crate::home::Home;
use crate::win;

/// The shared memory's name.
pub const MEMORY: &str = "Local\\Vigil-Cover";
pub const MAGIC: u32 = 0x5647_4356;
pub const VERSION: u32 = 2;
pub const PROGRAM: &str = "VigilCover.exe";
/// Only the task scheduler can start it above everything without asking. Sign-in setup makes this task.
pub const TASK: &str = "\\Vigil\\Vigil Cover";
/// Held by the one that runs.
pub const ONLY_ONE: &str = "Local\\Vigil-Cover-One";

/// What [`Shared::flags`] asks for.
pub mod flags {
    /// Cover every monitor but the prompt's.
    pub const OTHERS: u32 = 1;
    /// Cover the prompt's.
    pub const STAGE: u32 = 2;
    /// Keep physical keys and clicks from admin windows, which the lock's hooks can't.
    pub const GUARD_INPUT: u32 = 4;
    /// Be there for screen capture too.
    pub const SHOW_CAPTURE: u32 = 8;
    /// With `STAGE` off: cover the prompt's monitor except for [`super::Shared::hole`].
    pub const HOLE: u32 = 16;
    /// Give the front to the prompt's window. Asked each time this turns on.
    pub const FOCUS: u32 = 32;
}

/// No word from the lock for this long: the cover stops keeping input.
pub const QUIET_AFTER_MS: i64 = 4_000;
/// And for this long: it goes.
pub const LEAVE_AFTER_MS: i64 = 15_000;
/// No word from the cover for this long: it isn't there.
const ALIVE_MS: i64 = 2_000;

/// The memory both have open. All times are `GetTickCount64`.
#[repr(C)]
pub struct Shared {
    /// [`MAGIC`], written last: until then there's nothing to read.
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub owner: AtomicU32,
    pub flags: AtomicU32,
    /// The prompt's window.
    pub stage: AtomicU64,
    /// The lock is still here, about twice a second.
    pub beat: AtomicI64,
    /// The cover is still here.
    pub cover_beat: AtomicI64,
    /// Goes up with each key or click the cover kept from an admin window.
    pub physical: AtomicI32,
    pub cover: AtomicU32,
    /// Left, top, right, bottom, in physical pixels.
    pub hole: [AtomicI32; 4],
    pub spare: [AtomicU32; 16],
}

const _: () = assert!(size_of::<Shared>() == 128);

/// What to cover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Wish {
    pub(crate) others: bool,
    pub(crate) stage: bool,
    pub(crate) guard_input: bool,
    /// The prompt's monitor is covered except here.
    pub(crate) hole: Option<Area>,
    pub(crate) focus: bool,
}

/// How the program is started. True if it was.
pub(crate) type Launch = Arc<dyn Fn() -> bool + Send + Sync>;

/// Through the task scheduler, if sign-in setup put it there.
#[cfg(not(test))]
pub(crate) fn installed() -> Option<Launch> {
    use crate::signin::INSTALL_FOLDER;
    let program = soltex_win::paths::program_files()?.join(INSTALL_FOLDER).join(PROGRAM);
    program.exists().then(|| -> Launch { Arc::new(|| win::run_quietly("schtasks.exe", &["/Run", "/TN", TASK], Duration::from_secs(5))) })
}

pub(crate) struct Cover {
    home: Home,
    memory: Option<Arc<win::Shared>>,
    launch: Option<Launch>,
    show_capture: bool,
    tries: Mutex<Tries>,
    closed: Arc<AtomicBool>,
}

struct Tries {
    last: i64,
    failures: i64,
}

impl Cover {
    /// There's none.
    pub(crate) fn none(home: &Home) -> Self {
        Self {
            home: home.clone(),
            memory: None,
            launch: None,
            show_capture: false,
            tries: Mutex::new(Tries { last: 0, failures: 0 }),
            closed: Arc::default(),
        }
    }

    /// Starts it, in the background. `stage` is the prompt's window.
    pub(crate) fn start(home: &Home, launch: Launch, stage: isize, show_capture: bool) -> Self {
        let name = if home.is_test() { home.name("Vigil-Cover") } else { MEMORY.to_owned() };
        let memory = match win::Shared::create(&name, size_of::<Shared>()) {
            Ok(memory) => Arc::new(memory),
            Err(error) => {
                home.log(format!("Cover: shared memory failed: {error}"));
                return Self::none(home);
            }
        };
        let shared = view(&memory);
        shared.flags.store(0, Relaxed);
        shared.owner.store(std::process::id(), Relaxed);
        shared.stage.store(stage as u64, Relaxed);
        shared.beat.store(tick_ms(), Relaxed);
        shared.cover_beat.store(0, Relaxed);
        shared.physical.store(0, Relaxed);
        shared.cover.store(0, Relaxed);
        shared.version.store(VERSION, Relaxed);
        shared.magic.store(MAGIC, Release);
        let mut me = Self::none(home);
        (me.memory, me.launch, me.show_capture) = (Some(memory), Some(launch), show_capture);
        me.launch();
        me
    }

    fn shared(&self) -> Option<&Shared> {
        self.memory.as_deref().filter(|_| !self.closed.load(Relaxed)).map(view)
    }

    fn launch(&self) {
        let (Some(launch), Some(memory)) = (self.launch.clone(), self.memory.clone()) else { return };
        self.tries.lock().unwrap_or_else(PoisonError::into_inner).last = tick_ms();
        let (home, closed) = (self.home.clone(), self.closed.clone());
        let _ = std::thread::Builder::new().name("Vigil cover".into()).spawn(move || {
            if !launch() {
                home.log("Cover: not installed.");
                return;
            }
            let up = (0..40).any(|_| {
                std::thread::sleep(Duration::from_millis(100));
                closed.load(Relaxed) || alive(view(&memory))
            });
            if !closed.load(Relaxed) {
                home.log(if up { "Cover: up, above everything." } else { "Cover: did not come up." });
            }
        });
    }

    /// It's up and answering.
    pub(crate) fn alive(&self) -> bool {
        self.shared().is_some_and(alive)
    }

    /// Its process, or 0.
    pub(crate) fn process(&self) -> u32 {
        self.shared().map_or(0, |shared| shared.cover.load(Relaxed))
    }

    /// Counts the physical input it kept from an admin window.
    pub(crate) fn physical(&self) -> i32 {
        self.shared().map_or(0, |shared| shared.physical.load(Relaxed))
    }

    /// Not up, though it's wanted: tries again now and then. It may have been installed since, or have died.
    pub(crate) fn retry(&self) {
        if self.shared().is_none() || self.alive() {
            return;
        }
        {
            let mut tries = self.tries.lock().unwrap_or_else(PoisonError::into_inner);
            if tick_ms() - tries.last < 20_000 * (1 + tries.failures.min(5)) {
                return;
            }
            tries.failures += 1;
        }
        self.launch();
    }

    /// What to cover. It takes effect within a twentieth of a second.
    pub(crate) fn set(&self, wish: Wish) {
        let Some(shared) = self.shared() else { return };
        let mut bits = 0;
        for (on, bit) in [
            (wish.others, flags::OTHERS),
            (wish.stage, flags::STAGE),
            (wish.guard_input, flags::GUARD_INPUT),
            (wish.hole.is_some(), flags::HOLE),
            (wish.focus, flags::FOCUS),
            (self.show_capture, flags::SHOW_CAPTURE),
        ] {
            bits |= if on { bit } else { 0 };
        }
        if let Some(hole) = wish.hole {
            for (place, value) in shared.hole.iter().zip([hole.x, hole.y, hole.x + hole.width, hole.y + hole.height]) {
                place.store(value, Relaxed);
            }
        }
        shared.flags.store(bits, Release);
    }

    /// The lock is still here. The cover comes down by itself if it stops saying so.
    pub(crate) fn beat(&self) {
        if let Some(shared) = self.shared() {
            shared.beat.store(tick_ms(), Relaxed);
        }
    }

    /// Takes it down.
    pub(crate) fn close(&self) {
        self.set(Wish::default());
        if let Some(shared) = self.shared() {
            // As good as a lock that has gone, which is what it leaves for.
            shared.beat.store(i64::MIN / 2, Relaxed);
        }
        self.closed.store(true, Relaxed);
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        self.close();
    }
}

fn view(memory: &win::Shared) -> &Shared {
    // It's at least this big, zeroed when new, and made of nothing but atomics.
    unsafe { &*memory.address().cast() }
}

fn alive(shared: &Shared) -> bool {
    tick_ms() - shared.cover_beat.load(Relaxed) < ALIVE_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use std::sync::atomic::Ordering::Acquire;

    #[test]
    fn the_cover_reads_what_the_lock_wants() {
        let home = Scratch::new();
        let name = home.name("Vigil-Cover");
        // The pretend program finds the memory there already, and says it's up.
        let launch: Launch = Arc::new(move || {
            let theirs = win::Shared::open(&name, size_of::<Shared>()).unwrap();
            let shared = view(&theirs);
            assert_eq!((shared.magic.load(Acquire), shared.version.load(Relaxed)), (MAGIC, 2));
            shared.cover.store(7, Relaxed);
            shared.physical.store(3, Relaxed);
            shared.cover_beat.store(tick_ms() + 60_000, Relaxed);
            true
        });
        let cover = Cover::start(&home, launch, 0x1234, true);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !home.log_text().contains("Cover: up, above everything.") {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(cover.alive());
        assert_eq!((cover.process(), cover.physical()), (7, 3));

        let theirs = win::Shared::open(&home.name("Vigil-Cover"), size_of::<Shared>()).unwrap();
        let shared = view(&theirs);
        cover.set(Wish { others: true, hole: Some(Area { x: -5, y: 1, width: 10, height: 2 }), ..Default::default() });
        assert_eq!(shared.flags.load(Relaxed), flags::OTHERS | flags::HOLE | flags::SHOW_CAPTURE);
        assert_eq!(shared.hole.each_ref().map(|n| n.load(Relaxed)), [-5, 1, 5, 3]);
        assert_eq!((shared.stage.load(Relaxed), shared.owner.load(Relaxed)), (0x1234, std::process::id()));
        cover.close();
        assert_eq!(shared.flags.load(Relaxed) & !flags::SHOW_CAPTURE, 0);
        assert!(tick_ms() - shared.beat.load(Relaxed) > LEAVE_AFTER_MS);
        assert!(!cover.alive() && cover.process() == 0);
    }

    #[test]
    fn without_one_nothing_happens() {
        let cover = Cover::none(&Scratch::new());
        cover.set(Wish { others: true, ..Default::default() });
        cover.beat();
        cover.retry();
        assert!(!cover.alive());
    }
}

//! Draws on a thread of its own. A graphics driver can keep whoever calls it waiting for seconds on a busy PC, and neither the
//! countdown nor the PIN waits for that.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::core::Result;

use crate::backdrop::{Backdrop, Idle};
use crate::canvas::{Canvas, Plainly, Surface, Way};
use crate::crew;
use crate::home::Home;
use crate::paint::Paint;
use crate::scene::Stage;
use crate::theme::Rgb;
use crate::win::{Event, guarded};

/// What a window shows.
pub(crate) enum View {
    Black,
    /// The prompt or the alarm, over what's there while nobody is.
    Stage(Arc<Stage>, Option<Arc<Idle>>),
    Alarm(Arc<Backdrop>),
    Idle(Arc<Idle>),
}

impl View {
    pub(crate) fn draw(&self, paint: &Paint<'_>, now: f64) -> Result<()> {
        match self {
            Self::Black => {
                paint.clear(Rgb::BLACK);
                Ok(())
            }
            Self::Stage(stage, under) => stage.draw(paint, now, under.as_deref()),
            Self::Alarm(alarm) => alarm.draw(paint, now, Rgb::BLACK),
            Self::Idle(idle) => idle.draw(paint),
        }
    }

    fn plainly(&self) -> Plainly {
        match self {
            Self::Stage(stage, _) => stage.plainly(),
            Self::Alarm(alarm) => Plainly { board: alarm.color(), text: String::new() },
            Self::Black | Self::Idle(_) => Plainly { board: Rgb::BLACK, text: String::new() },
        }
    }
}

/// One drawing.
struct Show {
    window: isize,
    size: (i32, i32),
    view: View,
    now: f64,
}

#[derive(Default)]
struct Slot {
    waiting: Vec<Show>,
    /// Windows that are closed, or are about to be.
    going: Vec<isize>,
    /// It has had something to do since then.
    since: Option<Instant>,
    closed: bool,
}

impl Slot {
    fn is_going(&self, window: isize) -> bool {
        self.closed || self.going.contains(&window)
    }
}

#[derive(Default)]
struct Table {
    slot: Mutex<Slot>,
    changed: Condvar,
}

impl Table {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct Drawer {
    table: Arc<Table>,
    way: Way,
}

/// Nothing takes this long to draw, whatever else the PC is doing.
const STUCK: Duration = Duration::from_secs(6);

/// How long the first drawer of this process takes over its next drawing, in milliseconds, like a driver that has stopped answering.
#[cfg(test)]
pub(crate) static STALL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Drawer {
    /// Sets `done` whenever it's ready for more. `late` turns true if it has still drawn something after it was let go of.
    pub(crate) fn start(home: &Home, way: Way, done: Arc<Event>, late: Arc<AtomicBool>) -> Self {
        let table = Arc::new(Table::default());
        let (theirs, home) = (table.clone(), home.clone());
        let started = std::thread::Builder::new().name("Vigil drawing".into()).spawn(move || {
            crew::wait_until_there(Duration::from_secs(2)); // a driver may take long to load
            let mut canvas = Canvas::new(&home, way);
            let mut surfaces: HashMap<isize, Surface> = HashMap::new();
            loop {
                let round = {
                    let mut slot = theirs.slot();
                    loop {
                        if slot.closed {
                            return;
                        }
                        if !slot.waiting.is_empty() {
                            break std::mem::take(&mut slot.waiting);
                        }
                        slot.since = None;
                        done.set();
                        slot = theirs.changed.wait(slot).unwrap_or_else(PoisonError::into_inner);
                    }
                };
                for show in round {
                    let surface = surfaces.entry(show.window).or_default();
                    #[cfg(test)]
                    std::thread::sleep(Duration::from_millis(STALL.swap(0, Relaxed)));
                    guarded((), || {
                        let window = HWND(show.window as *mut _);
                        let going = || theirs.slot().is_going(show.window);
                        canvas.draw(window, show.size, surface, &|paint| show.view.draw(paint, show.now), &|| show.view.plainly(), &going);
                    });
                    if matches!(show.view, View::Black) {
                        surface.let_go();
                    }
                }
                surfaces.retain(|&window, _| !theirs.slot().is_going(window));
                if !surfaces.values().any(Surface::is_held) {
                    canvas.rest();
                }
                if theirs.slot().closed {
                    late.store(true, Relaxed);
                    done.set();
                }
            }
        });
        if started.is_err() {
            table.slot().since = Some(Instant::now());
        }
        Self { table, way }
    }

    /// Draws this next, instead of whatever was still waiting for this window.
    pub(crate) fn show(&self, window: HWND, size: (i32, i32), view: View, now: f64) {
        let mut slot = self.table.slot();
        let window = window.0 as isize;
        slot.going.retain(|&other| other != window); // a new one can have an old one's number
        slot.waiting.retain(|show| show.window != window);
        slot.waiting.push(Show { window, size, view, now });
        slot.since.get_or_insert_with(Instant::now);
        drop(slot);
        self.table.changed.notify_one();
    }

    /// This window is about to be closed.
    pub(crate) fn forget(&self, window: HWND) {
        let mut slot = self.table.slot();
        let window = window.0 as isize;
        slot.waiting.retain(|show| show.window != window);
        slot.going.push(window);
    }

    /// All of them are. Nothing more is drawn.
    pub(crate) fn close(&self) {
        self.table.slot().closed = true;
        self.table.changed.notify_one();
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.table.slot().since.is_some()
    }

    /// Is something wrong with it that simpler drawing could be without?
    pub(crate) fn is_stuck(&self) -> bool {
        self.way < Way::Plain && self.table.slot().since.is_some_and(|since| since.elapsed() > STUCK)
    }
}

impl Drop for Drawer {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VigilConfig;
    use crate::displays::Area;
    use crate::film::Picture;
    use crate::home::scratch::Scratch;
    use crate::testing::desktop::Hidden;
    use crate::window::Window;

    #[test]
    fn whoever_asks_never_waits_and_the_last_thing_asked_for_is_what_is_drawn() {
        let home = Scratch::new();
        let asking = std::thread::spawn(move || {
            let _desktop = Hidden::for_this_thread();
            let area = Area { x: 0, y: 0, width: 320, height: 200 };
            let windows = [Window::new(area, false).unwrap(), Window::new(Area { x: 320, ..area }, false).unwrap()];
            let (done, late) = (Arc::new(Event::new().unwrap()), Arc::new(AtomicBool::new(false)));
            let drawer = Drawer::start(&home, Way::Software, done.clone(), late.clone());
            let mut stage = Arc::new(Stage::new(&home, &VigilConfig::default(), &|file, _| Picture::still(&file)));
            Arc::make_mut(&mut stage).reveal(0.0);
            for number in 0..50 {
                let view = if number % 2 == 0 { View::Stage(stage.clone(), None) } else { View::Black };
                drawer.show(windows[number % 2].handle(), (320, 200), view, 1e6);
            }
            assert!(drawer.table.slot().waiting.len() <= 2, "one for each window at most");
            let started = Instant::now();
            while drawer.is_busy() {
                assert!(started.elapsed() < Duration::from_secs(20));
                done.handle().signaled(50);
            }
            assert!(!drawer.is_stuck());
            // Closed with something still to be drawn on it.
            drawer.show(windows[0].handle(), (320, 200), View::Stage(stage, None), 1e6);
            drawer.forget(windows[0].handle());
            drop(windows);
            while drawer.is_busy() {
                done.handle().signaled(50);
            }
            drop(drawer);
            assert!(!late.load(Relaxed), "there was nothing left to draw");
            assert!(!home.log_text().contains("failed"), "{}", home.log_text());
        });
        asking.join().unwrap();
    }

    #[test]
    fn one_that_has_not_answered_for_a_while_is_stuck() {
        let since = |seconds| {
            let table = Arc::new(Table::default());
            table.slot().since = Instant::now().checked_sub(Duration::from_secs(seconds));
            table
        };
        assert!(Drawer { table: since(7), way: Way::Card }.is_stuck());
        assert!(!Drawer { table: since(1), way: Way::Card }.is_stuck());
        assert!(!Drawer { table: since(7), way: Way::Plain }.is_stuck(), "there's nothing simpler");
    }
}

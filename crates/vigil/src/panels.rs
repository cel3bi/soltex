//! Switches monitors themselves off and on, over DDC/CI. The video outputs stay active, so Windows never sees a monitor leave and
//! windows never move. Which ones are off is written down first, so a crash is put right by whoever runs next.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::clock::tick_ms;
use crate::displays::{Monitor, Monitors, model};
use crate::home::Home;

/// Finds the switch in a monitor.
pub(crate) trait Ddc: Send + Sync {
    fn open(&self, monitor: isize) -> Option<Box<dyn Switch>>;
}

pub(crate) trait Switch {
    fn set(&self, on: bool) -> bool;
    fn is_on(&self) -> Option<bool>;
}

/// The real thing. Not in test builds at all.
#[cfg(not(test))]
pub(crate) struct Wire;

#[cfg(not(test))]
mod wire {
    use super::{Ddc, Switch, Wire};
    use windows::Win32::Devices::Display::{
        DestroyPhysicalMonitor, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply,
        PHYSICAL_MONITOR, SetVCPFeature,
    };
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Gdi::HMONITOR;

    /// The power mode, and what it takes.
    const POWER: u8 = 0xD6;
    const ON: u32 = 1;
    const OFF: u32 = 4;

    struct Panel(HANDLE);

    impl Ddc for Wire {
        fn open(&self, monitor: isize) -> Option<Box<dyn Switch>> {
            let monitor = HMONITOR(monitor as *mut _);
            let mut count = 0;
            let mut panel = [PHYSICAL_MONITOR::default()];
            unsafe {
                GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).ok()?;
                if count != 1 {
                    return None; // duplicated screens: there's no telling which is which
                }
                GetPhysicalMonitorsFromHMONITOR(monitor, &mut panel).ok()?;
            }
            Some(Box::new(Panel(panel[0].hPhysicalMonitor)))
        }
    }

    impl Switch for Panel {
        fn set(&self, on: bool) -> bool {
            unsafe { SetVCPFeature(self.0, POWER, if on { ON } else { OFF }) != 0 }
        }
        fn is_on(&self) -> Option<bool> {
            let mut mode = 0;
            (unsafe { GetVCPFeatureAndVCPFeatureReply(self.0, POWER, None, &mut mode, None) } != 0).then_some(mode == ON)
        }
    }

    impl Drop for Panel {
        fn drop(&mut self) {
            let _ = unsafe { DestroyPhysicalMonitor(self.0) };
        }
    }
}

/// No monitor has a switch.
pub(crate) struct NoSwitches;

impl Ddc for NoSwitches {
    fn open(&self, _: isize) -> Option<Box<dyn Switch>> {
        None
    }
}

/// Every command runs on one thread of its own: DDC/CI is slow, and must not overlap. A monitor that never answers holds nobody up.
pub(crate) struct Panels {
    work: Sender<Job>,
    inner: Arc<Inner>,
}

struct Inner {
    home: Home,
    ddc: Arc<dyn Ddc>,
    monitors: Arc<dyn Monitors>,
    /// The latest wish for each panel. An older one still waiting is skipped.
    wanted: Mutex<HashMap<String, bool>>,
    last_change: AtomicI64,
    /// How long to give a panel to wake up. Longer with each try.
    patience: Duration,
}

enum Job {
    Set(Monitor, bool),
    WakeAll(Sender<bool>),
}

impl Panels {
    pub(crate) fn new(home: &Home, ddc: Arc<dyn Ddc>, monitors: Arc<dyn Monitors>) -> Self {
        Self::with(home, ddc, monitors, Duration::from_millis(200))
    }

    fn with(home: &Home, ddc: Arc<dyn Ddc>, monitors: Arc<dyn Monitors>, patience: Duration) -> Self {
        let inner =
            Arc::new(Inner { home: home.clone(), ddc, monitors, wanted: Mutex::default(), last_change: (i64::MIN / 2).into(), patience });
        let (work, jobs) = channel();
        let worker = inner.clone();
        let _ = std::thread::Builder::new().name("Vigil panels".into()).spawn(move || {
            for job in jobs {
                match job {
                    Job::Set(monitor, on) => worker.set(&monitor, on),
                    Job::WakeAll(done) => {
                        let _ = done.send(worker.wake_all());
                    }
                }
            }
        });
        Self { work, inner }
    }

    /// Switches one, soon. Only for a monitor the owner chose to have switched off.
    pub(crate) fn request(&self, monitor: &Monitor, on: bool) {
        self.inner.last_change.store(tick_ms(), Relaxed);
        self.inner.wanted.lock().unwrap_or_else(PoisonError::into_inner).insert(monitor.id.to_uppercase(), on);
        let _ = self.work.send(Job::Set(monitor.clone(), on));
    }

    /// When a panel was last told to do something. Its own USB hub comes and goes with it.
    pub(crate) fn last_change(&self) -> i64 {
        self.inner.last_change.load(Relaxed)
    }

    /// Wakes everything that this or a crashed run switched off. Slow: waits up to the limit. True if all of them said they're on.
    pub(crate) fn wake_all(&self, limit: Duration) -> bool {
        self.start_waking().recv_timeout(limit).unwrap_or(false)
    }

    /// The same, without waiting. True arrives once all of them have said they're on.
    pub(crate) fn start_waking(&self) -> Receiver<bool> {
        self.inner.wanted.lock().unwrap_or_else(PoisonError::into_inner).clear(); // nothing still waiting may switch one off again
        let (done, is_done) = channel();
        let _ = self.work.send(Job::WakeAll(done));
        is_done
    }
}

impl Inner {
    fn set(&self, monitor: &Monitor, on: bool) {
        if self.wanted.lock().unwrap_or_else(PoisonError::into_inner).get(&monitor.id.to_uppercase()) != Some(&on) {
            return;
        }
        if on {
            if self.wake(&monitor.id, monitor.handle) {
                forget(&self.home, &monitor.id);
            }
            return;
        }
        let Some(panel) = self.ddc.open(monitor.handle) else { return };
        remember(&self.home, &monitor.id);
        let ok = panel.set(false);
        self.home.log(format!("Panel {} standby {}.", monitor.model(), if ok { "sent" } else { "rejected" }));
        if !ok {
            forget(&self.home, &monitor.id);
        }
    }

    fn wake_all(&self) -> bool {
        let off = switched_off(&self.home);
        if off.is_empty() {
            return true;
        }
        let monitors = self.monitors.now();
        let mut all = true;
        for id in off {
            let awake =
                monitors.iter().find(|monitor| monitor.id.eq_ignore_ascii_case(&id)).is_some_and(|monitor| self.wake(&id, monitor.handle));
            if awake {
                forget(&self.home, &id);
            }
            all &= awake;
        }
        all
    }

    /// Tries a few times, and looks for the panel again in between: waking up, it may have come back as a new one.
    fn wake(&self, id: &str, mut handle: isize) -> bool {
        for attempt in 1..=4 {
            if let Some(panel) = self.ddc.open(handle) {
                panel.set(true);
                std::thread::sleep(self.patience * attempt);
                if panel.is_on() == Some(true) {
                    self.home.log(format!("Panel {} awake.", model(id)));
                    return true;
                }
            }
            if let Some(again) = self.monitors.now().iter().find(|monitor| monitor.id.eq_ignore_ascii_case(id)) {
                handle = again.handle;
            }
        }
        self.home.log(format!("Panel {} did not confirm wake.", model(id)));
        false
    }
}

// ---- which ones are off ----

/// The panels Vigil switched off and hasn't seen come back on.
pub(crate) fn switched_off(home: &Home) -> Vec<String> {
    let bytes = soltex_win::files::read_limited(&home.folder().join("panels-off.json"), 1 << 20).unwrap_or_default();
    let list: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap_or_default();
    list.into_iter().filter_map(|id| id.as_str().map(str::to_owned)).collect()
}

fn remember(home: &Home, id: &str) {
    change(home, id, true);
}

fn forget(home: &Home, id: &str) {
    change(home, id, false);
}

fn change(home: &Home, id: &str, off: bool) {
    let before = switched_off(home);
    let mut after: Vec<&String> = before.iter().filter(|other| !other.eq_ignore_ascii_case(id)).collect();
    let id = id.to_owned();
    if off {
        after.push(&id);
    } else if after.len() == before.len() {
        return;
    }
    let text = serde_json::to_vec(&after).unwrap_or_default();
    if let Err(error) = soltex_win::files::write_atomic(&home.folder().join("panels-off.json"), &text) {
        home.log(format!("Could not save panel state: {error}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::displays::pretend::Pretend;
    use crate::home::scratch::Scratch;

    /// Two monitors, one of which takes a few tries.
    #[derive(Default)]
    struct Desk {
        said: Mutex<Vec<bool>>,
        deaf: Mutex<u32>,
    }

    struct Panel(Arc<Desk>);

    impl Ddc for Arc<Desk> {
        fn open(&self, _: isize) -> Option<Box<dyn Switch>> {
            Some(Box::new(Panel(self.clone())))
        }
    }

    impl Switch for Panel {
        fn set(&self, on: bool) -> bool {
            self.0.said.lock().unwrap().push(on);
            true
        }
        fn is_on(&self) -> Option<bool> {
            let mut deaf = self.0.deaf.lock().unwrap();
            if *deaf > 0 {
                *deaf -= 1;
                return None;
            }
            self.0.said.lock().unwrap().last().copied()
        }
    }

    fn panels(home: &Home, desk: &Arc<Desk>) -> (Panels, Vec<Monitor>) {
        let monitors = Arc::new(Pretend::new("ONE 0 0 100 100;TWO 100 0 100 100"));
        let all = monitors.now();
        (Panels::with(home, Arc::new(desk.clone()), monitors, Duration::ZERO), all)
    }

    #[test]
    fn a_panel_that_is_off_is_written_down_until_it_is_back() {
        let (home, desk) = (Scratch::new(), Arc::new(Desk::default()));
        let (work, monitors) = panels(&home, &desk);
        work.request(&monitors[1], false);
        work.wake_all(Duration::ZERO); // too late to skip it, or in time: either way it ends up on
        assert!(work.wake_all(Duration::from_secs(10)));
        assert!(switched_off(&home).is_empty());
        assert_ne!(desk.said.lock().unwrap().last(), Some(&false));
        assert!(work.last_change() > 0);
    }

    #[test]
    fn a_crashed_run_is_put_right() {
        let (home, desk) = (Scratch::new(), Arc::new(Desk::default()));
        *desk.deaf.lock().unwrap() = 2;
        remember(&home, "two");
        remember(&home, "GONE");
        remember(&home, "Two"); // the same one
        assert_eq!(switched_off(&home), ["GONE", "Two"]);
        let (work, _) = panels(&home, &desk);
        assert!(!work.wake_all(Duration::from_secs(10))); // one isn't connected, so it stays on the list
        assert_eq!(switched_off(&home), ["GONE"]);
        assert!(home.log_text().contains("Panel Two awake."));
        assert_eq!(desk.said.lock().unwrap().len(), 3);
    }

    #[test]
    fn one_that_never_answers_stays_on_the_list() {
        let (home, desk) = (Scratch::new(), Arc::new(Desk::default()));
        *desk.deaf.lock().unwrap() = 100;
        remember(&home, "ONE");
        let (work, _) = panels(&home, &desk);
        assert!(!work.wake_all(Duration::from_secs(10)));
        assert_eq!(switched_off(&home), ["ONE"]);
        assert!(home.log_text().contains("Panel ONE did not confirm wake."));
    }

    #[test]
    fn a_broken_list_is_no_list() {
        let home = Scratch::new();
        std::fs::write(home.folder().join("panels-off.json"), "{oops").unwrap();
        assert!(switched_off(&home).is_empty());
    }
}

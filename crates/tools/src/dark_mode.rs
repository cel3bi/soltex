//! Automatic dark mode. Windows is switched only when the schedule is turned on and when the light or dark period begins,
//! so a choice made by hand in between stays until the next period.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use soltex_win::registry::{self, Hive, Value};
use soltex_win::wide;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};

use crate::lock;
use crate::settings::{DarkModeSettings, TimeOfDay};

/// Also how soon a changed clock or a PC waking up is noticed.
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Switches Windows and its apps between light and dark. Called from the schedule's own thread, so it may take a moment.
/// An error is a sentence for the person; the switch is tried again a minute later.
pub trait ThemeSwitch: Send + Sync {
    fn switch(&self, light: bool) -> Result<(), String>;
}

impl<F: Fn(bool) -> Result<(), String> + Send + Sync> ThemeSwitch for F {
    fn switch(&self, light: bool) -> Result<(), String> {
        self(light)
    }
}

/// Writes Windows' two values directly. The schedule changes them twice a day on purpose, so they are not entered in
/// History, and the drift check leaves them out while it is on.
pub struct WindowsTheme;

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

impl ThemeSwitch for WindowsTheme {
    fn switch(&self, light: bool) -> Result<(), String> {
        if write_theme(PERSONALIZE, light)
            .map_err(|error| format!("Windows could not be switched to {} mode: {}", mode(light), crate::plain(&error)))?
        {
            let area = wide("ImmersiveColorSet");
            unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    LPARAM(area.as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    None,
                );
            }
        }
        Ok(())
    }
}

fn mode(light: bool) -> &'static str {
    if light { "light" } else { "dark" }
}

/// True when something changed.
fn write_theme(key: &str, light: bool) -> std::io::Result<bool> {
    let mut changed = false;
    for name in ["AppsUseLightTheme", "SystemUsesLightTheme"] {
        if registry::read_u32(Hive::CurrentUser, key, name) != Some(u32::from(light)) {
            registry::write(Hive::CurrentUser, key, name, &Value::Dword(light.into()))?;
            changed = true;
        }
    }
    Ok(changed)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DarkModeSnapshot {
    /// The period Windows was last switched for: light or not. `None` while the schedule is off.
    pub light: Option<bool>,
    pub problem: Option<String>,
}

/// What the schedule last did, and what to do now.
#[derive(Default)]
struct Schedule {
    settings: DarkModeSettings,
    state: DarkModeSnapshot,
}

impl Schedule {
    /// What to switch to now, if anything.
    fn due(&mut self, now: TimeOfDay) -> Option<bool> {
        if !self.settings.on {
            self.state = DarkModeSnapshot::default(); // turned on again, it applies the current period
            return None;
        }
        let light = self.settings.light_at(now);
        (self.state.light != Some(light)).then_some(light)
    }
}

struct Shared {
    schedule: Mutex<(Schedule, bool)>,
    wake: Condvar,
}

type Clock = Box<dyn Fn() -> TimeOfDay + Send>;

/// Follows the schedule on a thread of its own, which ends when this is dropped.
pub struct DarkModeSchedule {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl DarkModeSchedule {
    /// `changed` runs after every switch and every new problem, on the schedule's thread: pages that show the mode read it
    /// again.
    pub fn start(settings: DarkModeSettings, theme: Arc<dyn ThemeSwitch>, changed: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_clock(settings, theme, changed, Box::new(local_time), CHECK_EVERY)
    }

    fn with_clock(
        settings: DarkModeSettings,
        theme: Arc<dyn ThemeSwitch>,
        changed: Arc<dyn Fn() + Send + Sync>,
        clock: Clock,
        every: Duration,
    ) -> Self {
        let schedule = Schedule { settings, state: DarkModeSnapshot::default() };
        let shared = Arc::new(Shared { schedule: Mutex::new((schedule, false)), wake: Condvar::new() });
        let theirs = shared.clone();
        let run = move || run(&theirs, &*theme, &*changed, &clock, every);
        let thread = std::thread::Builder::new().name("Dark mode schedule".into()).spawn(run).ok();
        if thread.is_none() {
            lock(&shared.schedule).0.state.problem = Some("Automatic dark mode could not start.".into());
        }
        Self { shared, thread }
    }

    /// Takes over changed settings and returns at once.
    pub fn apply(&self, settings: DarkModeSettings) {
        lock(&self.shared.schedule).0.settings = settings;
        self.shared.wake.notify_all();
    }

    pub fn snapshot(&self) -> DarkModeSnapshot {
        lock(&self.shared.schedule).0.state.clone()
    }
}

impl Drop for DarkModeSchedule {
    fn drop(&mut self) {
        lock(&self.shared.schedule).1 = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(shared: &Shared, theme: &dyn ThemeSwitch, changed: &dyn Fn(), clock: &Clock, every: Duration) {
    let mut schedule = lock(&shared.schedule);
    while !schedule.1 {
        if let Some(light) = schedule.0.due(clock()) {
            drop(schedule);
            let switched = catch_unwind(AssertUnwindSafe(|| theme.switch(light)))
                .unwrap_or_else(|_| Err(format!("Windows could not be switched to {} mode.", mode(light))));
            let next = match switched {
                Ok(()) => DarkModeSnapshot { light: Some(light), problem: None },
                Err(problem) => DarkModeSnapshot { light: lock(&shared.schedule).0.state.light, problem: Some(problem) },
            };
            let news = std::mem::replace(&mut lock(&shared.schedule).0.state, next.clone()) != next;
            if news {
                let _ = catch_unwind(AssertUnwindSafe(changed));
            }
            schedule = lock(&shared.schedule);
            // Settings may have changed meanwhile; only a failed switch waits.
            if next.problem.is_none() {
                continue;
            }
        }
        if schedule.1 {
            break;
        }
        // With the schedule off there is nothing to look at until the settings change.
        let wait = if schedule.0.settings.on { every } else { Duration::MAX };
        schedule = shared.wake.wait_timeout(schedule, wait).unwrap_or_else(std::sync::PoisonError::into_inner).0;
    }
}

fn local_time() -> TimeOfDay {
    let now = unsafe { GetLocalTime() };
    TimeOfDay::from_seconds(u32::from(now.wHour) * 3600 + u32::from(now.wMinute) * 60 + u32::from(now.wSecond))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::RegistrySandbox;
    use std::sync::mpsc;

    fn at(hour: u32) -> TimeOfDay {
        TimeOfDay::new(hour, 0).unwrap()
    }

    fn on() -> DarkModeSettings {
        DarkModeSettings { on: true, ..DarkModeSettings::default() }
    }

    #[test]
    fn switches_only_when_the_period_changes() {
        let mut schedule = Schedule::default();
        let mut look = |settings, hour| {
            schedule.settings = settings;
            let due = schedule.due(at(hour));
            schedule.state.light = due.or(schedule.state.light);
            due
        };
        assert_eq!(look(DarkModeSettings::default(), 12), None, "off does nothing");
        assert_eq!(look(on(), 12), Some(true), "turned on at noon, light once");
        assert_eq!(look(on(), 13), None, "a choice made by hand stays");
        assert_eq!(look(on().with_light_from(at(6)).unwrap(), 13), None);
        assert_eq!(look(on(), 20), Some(false));
        assert_eq!(look(on(), 21), None);
        assert_eq!(look(DarkModeSettings::default(), 21), None);
        assert_eq!(look(on(), 21), Some(false), "turned on again, the current period applies");
    }

    #[test]
    fn runs_retries_and_stops() {
        let hour = Arc::new(Mutex::new(12));
        let (send, receive) = mpsc::channel();
        let failures = Arc::new(Mutex::new(0));
        let (clock, fails) = (hour.clone(), failures.clone());
        let theme = move |light: bool| {
            let mut fails = fails.lock().unwrap();
            if *fails > 0 {
                *fails -= 1;
                return Err("Not now.".to_owned());
            }
            send.send(light).map_err(|_| String::new())
        };
        let (news, told) = mpsc::channel();
        let changed = Arc::new(move || _ = news.send(()));
        let wait = Duration::from_secs(10);
        let schedule = DarkModeSchedule::with_clock(
            DarkModeSettings::default(),
            Arc::new(theme),
            changed,
            Box::new(move || at(*clock.lock().unwrap())),
            Duration::from_millis(5),
        );
        assert_eq!(receive.recv_timeout(Duration::from_millis(40)), Err(mpsc::RecvTimeoutError::Timeout));
        schedule.apply(on());
        assert_eq!(receive.recv_timeout(wait), Ok(true));
        told.recv_timeout(wait).unwrap();
        assert_eq!(schedule.snapshot(), DarkModeSnapshot { light: Some(true), problem: None });

        *failures.lock().unwrap() = 2;
        *hour.lock().unwrap() = 20;
        told.recv_timeout(wait).unwrap();
        assert_eq!(receive.recv_timeout(wait), Ok(false), "a switch that failed is tried again");
        told.recv_timeout(wait).unwrap();
        assert_eq!(schedule.snapshot(), DarkModeSnapshot { light: Some(false), problem: None });
        drop(schedule);
        assert!(receive.try_recv().is_err() && told.try_recv().is_err());
    }

    #[test]
    fn a_theme_is_written_once() {
        let sandbox = RegistrySandbox::new();
        assert!(write_theme(&sandbox.0, false).unwrap());
        assert!(!write_theme(&sandbox.0, false).unwrap());
        assert_eq!(registry::read_u32(Hive::CurrentUser, &sandbox.0, "SystemUsesLightTheme"), Some(0));
        registry::write(Hive::CurrentUser, &sandbox.0, "AppsUseLightTheme", &Value::Dword(1)).unwrap();
        assert!(write_theme(&sandbox.0, true).unwrap());
        assert_eq!(registry::read_u32(Hive::CurrentUser, &sandbox.0, "SystemUsesLightTheme"), Some(1));
    }
}

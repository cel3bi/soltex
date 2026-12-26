//! Keeps the taskbar showing what the settings ask for.
//!
//! Windows are watched only while a state that depends on them is on, and battery saver only while its state is: with
//! the Desktop look alone, nothing is. On Windows 10, or without a helper for this PC, nothing is watched or loaded
//! whatever is saved.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::catalog::{self, StyleRule};
use crate::events::{Signal, Watcher};
use crate::helper::{self, Confirmed, Failed, Helper, HelperStatus, Pause};
use crate::model::{TaskbarSettings, TaskbarState};
use crate::probe;
use crate::scroll::{ScrollVolume, VolumeCallback};
use crate::states::{self, DesktopSnapshot, Drawn, EventKinds, Looks};

/// Window events come in bursts (a drag moves a window many times a second): the states are worked out at most this
/// often.
const SETTLE: Duration = Duration::from_millis(100);
/// How often to look for a report that was late.
const LATE: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 5000 });

/// What the Taskbar page needs to know, besides the settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskbarStatus {
    /// Windows 11, whose taskbar this works with.
    pub supported: bool,
    /// Why the look and details cannot be used in this copy of the app on this PC.
    pub unavailable: Option<&'static str>,
    /// A change is being made right now.
    pub busy: bool,
    /// Why the last change to the look, or the helper as a whole, did not take effect.
    pub problem: Option<String>,
    /// Why some taskbar details could not be applied.
    pub details_problem: Option<String>,
    /// Set when Windows refused the scroll-for-volume hook.
    pub scroll_volume_problem: Option<&'static str>,
    /// Windows' accent colour (0xRRGGBB), for the swatch.
    pub accent: u32,
}

impl TaskbarStatus {
    /// Whether the look and details can be used here; their controls are off otherwise.
    pub fn usable(&self) -> bool {
        self.supported && self.unavailable.is_none()
    }

    /// The note above the looks.
    pub fn look_note(&self, settings: &TaskbarSettings) -> Option<&str> {
        if !self.supported {
            return Some(catalog::NEEDS_WINDOWS_11);
        }
        self.unavailable.or(if settings.only_details() { None } else { self.problem.as_deref() })
    }

    /// The note above the details: a problem that stops everything only when the details are all there is.
    pub fn details_note(&self, settings: &TaskbarSettings) -> Option<&str> {
        if !self.usable() || settings.tweaks.is_empty() {
            return None;
        }
        self.problem.as_deref().filter(|_| settings.only_details()).or(self.details_problem.as_deref())
    }

    pub fn scroll_volume_note(&self, settings: &TaskbarSettings) -> Option<&str> {
        self.scroll_volume_problem.filter(|_| settings.scroll_volume)
    }
}

/// The taskbar as the painter sees it: Explorer, its windows and the helper.
pub(crate) trait World: Send {
    /// Explorer's process and the taskbar's thread.
    fn tray(&self) -> Option<(u32, u32)>;
    fn capture(&self, events: EventKinds, battery: bool) -> DesktopSnapshot;
    fn accent(&self) -> u32;
    fn loaded(&self, process: u32) -> bool;
    fn others_loaded(&self, process: u32) -> bool;
    fn retire_others(&mut self, process: u32, pause: Pause) -> Result<(), Failed>;
    fn write(&mut self, resting: Drawn, global: Drawn, rules: &[StyleRule], per_taskbar: &[(isize, Drawn)]) -> std::io::Result<()>;
    fn signal(&self, process: u32);
    fn load(&self, process: u32, thread: u32, pause: Pause) -> Result<(), Failed>;
    fn confirm(&self, shows_something: bool, pause: Pause) -> Result<Confirmed, Failed>;
    fn answered(&self) -> bool;
    fn status(&self) -> Option<HelperStatus>;
}

struct Explorer(Helper);

impl World for Explorer {
    fn tray(&self) -> Option<(u32, u32)> {
        probe::tray().map(|tray| (tray.process, tray.thread))
    }
    fn capture(&self, events: EventKinds, battery: bool) -> DesktopSnapshot {
        probe::capture(events, battery)
    }
    fn accent(&self) -> u32 {
        probe::accent_color()
    }
    fn loaded(&self, process: u32) -> bool {
        self.0.is_loaded(process)
    }
    fn others_loaded(&self, process: u32) -> bool {
        self.0.others_loaded(process)
    }
    fn retire_others(&mut self, process: u32, pause: Pause) -> Result<(), Failed> {
        self.0.retire_others(process, pause)
    }
    fn write(&mut self, resting: Drawn, global: Drawn, rules: &[StyleRule], per_taskbar: &[(isize, Drawn)]) -> std::io::Result<()> {
        self.0.resting = resting;
        self.0.write(global, rules, per_taskbar)
    }
    fn signal(&self, process: u32) {
        self.0.signal(process);
    }
    fn load(&self, process: u32, thread: u32, pause: Pause) -> Result<(), Failed> {
        self.0.load(process, thread, pause)
    }
    fn confirm(&self, shows_something: bool, pause: Pause) -> Result<Confirmed, Failed> {
        self.0.confirm(shows_something, pause)
    }
    fn answered(&self) -> bool {
        self.0.answered()
    }
    fn status(&self) -> Option<HelperStatus> {
        self.0.status()
    }
}

/// What the helper was last told to draw, so a window change writes only when a look actually changes.
#[derive(Clone, Debug, PartialEq)]
struct Last {
    global: Drawn,
    per_taskbar: Vec<(isize, Drawn)>,
    rules: Vec<StyleRule>,
    process: u32,
}

/// Which taskbars, in which Explorer, a check of the helper's matching was made for.
type Taskbars = (u32, Vec<isize>);

struct Painter<W> {
    world: W,
    last: Option<Last>,
    /// Whether the helper told these taskbars apart.
    apart: Option<(Taskbars, bool)>,
    accent: Option<u32>,
    /// The Explorer whose other helper builds were already set back.
    retired: u32,
    /// The helper's last report was late.
    late: bool,
    problem: Option<String>,
    details_problem: Option<String>,
}

impl<W: World> Painter<W> {
    fn new(world: W) -> Self {
        Self { world, last: None, apart: None, accent: None, retired: 0, late: false, problem: None, details_problem: None }
    }

    /// Windows' accent colour, read again only after it may have changed.
    fn accent(&mut self) -> u32 {
        *self.accent.get_or_insert_with(|| self.world.accent())
    }

    /// The Desktop look: what the taskbar shows while no other state applies, or without the app.
    fn desktop_look(&mut self, settings: &TaskbarSettings) -> Drawn {
        let look = settings.look(TaskbarState::Desktop);
        states::resolve(look, if look.use_accent { self.accent() } else { 0 })
    }

    /// Whether there is anything to do for these settings as the app starts.
    fn needed(&self, settings: &TaskbarSettings) -> bool {
        settings.configured()
            || self.world.tray().is_some_and(|(process, _)| self.world.loaded(process) || self.world.others_loaded(process))
    }

    /// Draws, and turns what can go wrong into a sentence for the page. `false` when nothing changed or the app quits.
    fn apply(&mut self, settings: &TaskbarSettings, confirm: bool, pause: Pause) -> bool {
        match self.draw(settings, confirm, pause) {
            Ok(changed) => changed,
            Err(Failed::Stopped) => false,
            Err(Failed::Problem(problem)) => {
                (self.problem, self.details_problem, self.late) = (Some(problem), None, false);
                true
            }
        }
    }

    /// Tells the helper what to draw now and, for a confirmed pass, waits for its report. `false` when a window change
    /// left every look as it was. An earlier problem stays unless the pass was confirmed, found one or loaded the
    /// helper, so a window change never hides it.
    fn draw(&mut self, settings: &TaskbarSettings, confirm: bool, pause: Pause) -> Result<bool, Failed> {
        let events = states::events_for(&settings.states);
        let snapshot = self.world.capture(events, settings.states.enabled(TaskbarState::BatterySaver));
        let accent = if settings.uses_accent() { self.accent() } else { 0 };
        let looks = Looks::new(&snapshot, &settings.states, accent);
        let rules = catalog::rules_for(&settings.tweaks);
        let tray = self.world.tray();
        let process = tray.map_or(0, |(process, _)| process);
        let mut windows: Vec<isize> = looks.per_taskbar.iter().map(|(window, _)| *window).collect();
        windows.sort_unstable();
        let taskbars = (process, windows);
        let known = self.apart.as_ref().filter(|(of, _)| *of == taskbars).map(|(_, apart)| *apart);
        let mut next =
            Last { global: looks.global_to_write(known.unwrap_or(true)), per_taskbar: looks.per_taskbar.clone(), rules, process };
        if !confirm && self.last.as_ref() == Some(&next) {
            return Ok(false);
        }

        let nothing = !settings.configured();
        let entries = looks.entries();
        let resting = self.desktop_look(settings);
        if process != 0 && self.retired != process {
            // Builds from before an update stay in Explorer until it restarts. Without this one would keep drawing.
            if self.world.others_loaded(process) {
                self.world.retire_others(process, pause)?;
            }
            self.retired = process;
        }
        self.world.write(resting, next.global, &next.rules, entries)?;
        self.last = Some(next.clone());

        let mut found = Confirmed::default();
        let mut just_loaded = false;
        match tray {
            None => found.look = (!nothing).then(|| "The taskbar isn't running.".to_owned()),
            Some(_) if self.world.loaded(process) => self.world.signal(process),
            Some((_, thread)) if !nothing => match self.world.load(process, thread, pause) {
                Ok(()) => just_loaded = true,
                Err(Failed::Problem(problem)) => found.look = Some(problem),
                Err(stopped) => return Err(stopped),
            },
            Some(_) => {}
        }

        // Whether the helper told the taskbars apart is checked on every confirmed pass with looks of their own, and on
        // any pass once the taskbars change.
        let check = !entries.is_empty() && (confirm || known.is_none());
        if found.look.is_none() && (confirm || check) && process != 0 && self.world.loaded(process) {
            found = self.world.confirm(looks.shows_anything(next.global), pause)?;
            let told = self.world.status().and_then(|status| status.tells_apart(entries.len()));
            if let (None, true, Some(told)) = (&found.look, check, told) {
                self.apart = Some((taskbars, told));
                let wanted = looks.global_to_write(told);
                if wanted != next.global {
                    // Taskbars it cannot tell apart show the strongest state's look, not the Desktop look.
                    if !pause(Duration::ZERO) {
                        return Err(Failed::Stopped);
                    }
                    next.global = wanted;
                    self.world.write(resting, next.global, &next.rules, entries)?;
                    self.last = Some(next.clone());
                    self.world.signal(process);
                    if confirm {
                        found = self.world.confirm(looks.shows_anything(next.global), pause)?;
                    }
                }
            }
        }
        if confirm || found.look.is_some() {
            self.details_problem = found.details;
            self.late = found.late;
        }
        if confirm || found.look.is_some() || just_loaded {
            self.problem = found.look;
        }
        Ok(true)
    }

    /// States other than Desktop last only while the app watches: every taskbar goes back to the Desktop look, without
    /// waiting for the helper. The chosen looks and details stay, like any other setting. Written even while the helper
    /// is still starting, which then reads this; and should the app crash instead, the helper rests on its own.
    fn leave(&mut self, settings: &TaskbarSettings) {
        let Some(last) = self.last.take() else { return };
        let desktop = self.desktop_look(settings);
        let rules = catalog::rules_for(&settings.tweaks);
        if last.global == desktop && last.rules == rules && last.per_taskbar.iter().all(|(_, look)| *look == desktop) {
            return;
        }
        // Quitting: should this fail, the next start puts the right look back.
        if self.world.write(desktop, desktop, &rules, &[]).is_ok()
            && let Some((process, _)) = self.world.tray()
            && self.world.loaded(process)
        {
            self.world.signal(process);
        }
    }
}

#[derive(Default)]
struct Mail {
    settings: TaskbarSettings,
    apply: bool,
    /// When the first of the window events not looked at yet came.
    states_since: Option<Instant>,
    colors: bool,
    quit: bool,
}

struct Shared {
    mail: Mutex<Mail>,
    wake: Condvar,
    status: Mutex<TaskbarStatus>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn post(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut lock(&self.mail));
        self.wake.notify_all();
    }

    fn update(&self, change: impl FnOnce(&mut TaskbarStatus)) {
        let new = {
            let mut status = lock(&self.status);
            let before = status.clone();
            change(&mut status);
            *status != before
        };
        if new {
            (self.changed)();
        }
    }

    /// Waits that long; `false` as soon as the app quits.
    fn pause(&self, time: Duration) -> bool {
        let mail = lock(&self.mail);
        !self.wake.wait_timeout_while(mail, time, |mail| !mail.quit).unwrap_or_else(PoisonError::into_inner).0.quit
    }
}

/// Draws the taskbar as the settings ask, from start until it is dropped.
///
/// Dropping it puts every taskbar in the Desktop look, which stays while the app is not running, and stops its threads.
pub struct TaskbarService {
    shared: Arc<Shared>,
    painter: Option<JoinHandle<()>>,
}

impl TaskbarService {
    /// `data_root` is the app's data folder (the helper is copied to `Taskbar` inside it), `changed` is called on a
    /// worker thread whenever [`Self::snapshot`] has something new, and `volume` changes the volume by a number of wheel
    /// notches, up when positive (also on a worker thread).
    pub fn start(settings: TaskbarSettings, data_root: &Path, changed: Arc<dyn Fn() + Send + Sync>, volume: VolumeCallback) -> Self {
        let dll = helper::bundled();
        let supported = probe::windows_11();
        let unavailable = match &dll {
            Some(_) => None,
            None if helper::architecture_supported() => Some("Not included in this copy of the app."),
            None => Some("Not available on this PC."),
        };
        let root = data_root.to_owned();
        let world = move || Explorer(Helper::for_explorer(&root, dll.as_deref()));
        let mut running: Option<ScrollVolume> = None;
        let scroll = move |on: bool| {
            if on != running.is_some() {
                running = if on { ScrollVolume::start(volume.clone()) } else { None };
            }
            on == running.is_some()
        };
        Self::with(
            settings,
            TaskbarStatus { supported, unavailable, accent: probe::FALLBACK_ACCENT, ..Default::default() },
            changed,
            world,
            scroll,
        )
    }

    fn with<W: World>(
        settings: TaskbarSettings,
        status: TaskbarStatus,
        changed: Arc<dyn Fn() + Send + Sync>,
        world: impl FnOnce() -> W + Send + 'static,
        scroll: impl FnMut(bool) -> bool + Send + 'static,
    ) -> Self {
        let usable = status.usable();
        let mail = Mail { settings: settings.normalized(), ..Default::default() };
        let shared = Arc::new(Shared { mail: Mutex::new(mail), wake: Condvar::new(), status: Mutex::new(status), changed });
        let theirs = shared.clone();
        let painter = std::thread::Builder::new().name("Taskbar".into()).spawn(move || run(&theirs, usable, world, scroll)).ok();
        Self { shared, painter }
    }

    /// Takes the settings as they are now. Returns at once; the same settings again do nothing.
    pub fn apply(&self, settings: TaskbarSettings) {
        let settings = settings.normalized();
        self.shared.post(|mail| {
            if mail.settings != settings {
                mail.settings = settings;
                mail.apply = true;
            }
        });
    }

    /// Applies the settings once more, after a problem.
    pub fn try_again(&self) {
        self.shared.post(|mail| mail.apply = true);
    }

    pub fn snapshot(&self) -> TaskbarStatus {
        lock(&self.shared.status).clone()
    }
}

impl Drop for TaskbarService {
    fn drop(&mut self) {
        self.shared.post(|mail| mail.quit = true);
        if let Some(painter) = self.painter.take() {
            let _ = painter.join();
        }
    }
}

fn run<W: World>(shared: &Arc<Shared>, usable: bool, world: impl FnOnce() -> W, mut scroll: impl FnMut(bool) -> bool) {
    let mut painter = usable.then(|| Painter::new(world()));
    let events = shared.clone();
    let watcher = painter.as_ref().and_then(|_| {
        Watcher::start(Arc::new(move |signal| {
            let mut mail = lock(&events.mail);
            match signal {
                // Moving a window sends hundreds; one wakes the painter.
                Signal::States if mail.states_since.is_some() => return,
                Signal::States => mail.states_since = Some(Instant::now()),
                Signal::TaskbarCreated => mail.apply |= mail.settings.configured(),
                Signal::Colors => mail.colors = true,
            }
            drop(mail);
            events.wake.notify_all();
        }))
    });
    let pause = |time: Duration| shared.pause(time);

    let settings = lock(&shared.mail).settings.clone();
    let mut set_up = |settings: &TaskbarSettings| {
        if let Some(watcher) = &watcher {
            watcher.watch(states::events_for(&settings.states), settings.states.enabled(TaskbarState::BatterySaver));
        }
        let allowed = scroll(settings.scroll_volume);
        shared.update(|status| status.scroll_volume_problem = (!allowed).then_some("Windows did not allow the scroll-for-volume hook."));
    };
    let report = |painter: &Painter<W>, busy: bool| {
        shared.update(|status| {
            status.busy = busy;
            if !busy {
                status.problem.clone_from(&painter.problem);
                status.details_problem.clone_from(&painter.details_problem);
            }
        });
    };
    set_up(&settings);
    let accent = if usable { probe::accent_color() } else { probe::FALLBACK_ACCENT };
    shared.update(|status| status.accent = accent);
    let mut first = painter.as_ref().is_some_and(|painter| painter.needed(&settings));

    loop {
        let (settings, apply, colors) = {
            // A report that comes after all makes a new pass, which takes the problem off the page.
            let late = painter.as_ref().filter(|painter| painter.late);
            let (mut look, mut answered) = (Instant::now() + LATE, false);
            let mut mail = lock(&shared.mail);
            loop {
                if mail.quit {
                    let settings = mail.settings.clone();
                    drop(mail);
                    if let Some(painter) = &mut painter {
                        painter.leave(&settings);
                    }
                    return;
                }
                let due = mail.states_since.map(|since| (since + SETTLE).saturating_duration_since(Instant::now()));
                if let Some(painter) = late
                    && Instant::now() >= look
                {
                    answered = painter.world.answered();
                    look = Instant::now() + LATE;
                }
                if first || answered || mail.apply || mail.colors || due == Some(Duration::ZERO) {
                    break;
                }
                let until_look = late.map(|_| look.saturating_duration_since(Instant::now()));
                mail = match due.into_iter().chain(until_look).min() {
                    Some(left) => shared.wake.wait_timeout(mail, left).unwrap_or_else(PoisonError::into_inner).0,
                    None => shared.wake.wait(mail).unwrap_or_else(PoisonError::into_inner),
                };
            }
            mail.states_since = None;
            let apply = std::mem::take(&mut mail.apply) | std::mem::take(&mut first) | answered;
            (mail.settings.clone(), apply, std::mem::take(&mut mail.colors))
        };
        if colors {
            let accent = probe::accent_color();
            shared.update(|status| status.accent = accent);
        }
        if apply {
            set_up(&settings);
        }
        let Some(painter) = &mut painter else { continue };
        if colors {
            painter.accent = None;
            if !apply && !settings.uses_accent() {
                continue;
            }
        }
        if apply {
            report(painter, true);
        }
        painter.apply(&settings, apply, &pause);
        report(painter, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TaskbarLookKind, TaskbarStateLook};
    use crate::states::{TaskbarWindow, WindowFacts};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Debug, PartialEq)]
    enum Step {
        Retire,
        Write { resting: Drawn, global: Drawn, rules: usize, entries: Vec<(isize, Drawn)> },
        Signal,
        Load,
    }

    #[derive(Default)]
    struct Fake {
        steps: Vec<Step>,
        tray: Option<(u32, u32)>,
        desktop: DesktopSnapshot,
        loaded: bool,
        others: bool,
        load: Option<Failed>,
        confirmed: Confirmed,
        status: HelperStatus,
    }

    #[derive(Clone, Default)]
    struct Shell(Arc<Mutex<Fake>>);

    impl World for Shell {
        fn tray(&self) -> Option<(u32, u32)> {
            lock(&self.0).tray
        }
        fn capture(&self, events: EventKinds, battery: bool) -> DesktopSnapshot {
            let desktop = lock(&self.0).desktop.clone();
            DesktopSnapshot {
                windows: if events.windows { desktop.windows } else { vec![] },
                foreground: desktop.foreground.filter(|_| events.foreground),
                battery_saver: battery && desktop.battery_saver,
                ..desktop
            }
        }
        fn accent(&self) -> u32 {
            0x67C0
        }
        fn loaded(&self, _: u32) -> bool {
            lock(&self.0).loaded
        }
        fn others_loaded(&self, _: u32) -> bool {
            lock(&self.0).others
        }
        fn retire_others(&mut self, _: u32, _: Pause) -> Result<(), Failed> {
            let mut fake = lock(&self.0);
            fake.others = false;
            fake.steps.push(Step::Retire);
            Ok(())
        }
        fn write(&mut self, resting: Drawn, global: Drawn, rules: &[StyleRule], per_taskbar: &[(isize, Drawn)]) -> std::io::Result<()> {
            lock(&self.0).steps.push(Step::Write { resting, global, rules: rules.len(), entries: per_taskbar.to_vec() });
            Ok(())
        }
        fn signal(&self, _: u32) {
            lock(&self.0).steps.push(Step::Signal);
        }
        fn load(&self, _: u32, _: u32, pause: Pause) -> Result<(), Failed> {
            if !pause(Duration::ZERO) {
                return Err(Failed::Stopped);
            }
            let mut fake = lock(&self.0);
            fake.steps.push(Step::Load);
            match fake.load.take() {
                Some(failed) => Err(failed),
                None => {
                    fake.loaded = true;
                    Ok(())
                }
            }
        }
        fn confirm(&self, _: bool, _: Pause) -> Result<Confirmed, Failed> {
            Ok(lock(&self.0).confirmed.clone())
        }
        fn answered(&self) -> bool {
            !lock(&self.0).confirmed.late
        }
        fn status(&self) -> Option<HelperStatus> {
            Some(lock(&self.0).status)
        }
    }

    impl Shell {
        fn new() -> Self {
            let shell = Self::default();
            {
                let mut fake = lock(&shell.0);
                fake.tray = Some((7, 8));
                fake.desktop.taskbars = vec![TaskbarWindow { window: 1, monitor: 10 }, TaskbarWindow { window: 2, monitor: 20 }];
                fake.status = HelperStatus { targets: 5, mapped: Some(4), windows: Some(2), ..Default::default() };
            }
            shell
        }
        fn steps(&self) -> Vec<Step> {
            std::mem::take(&mut lock(&self.0).steps)
        }
        fn maximize_on(&self, monitor: Option<isize>) {
            lock(&self.0).desktop.windows = monitor
                .map(|monitor| WindowFacts { window: 9, monitor, visible: true, maximized: true, on_screen: true, ..Default::default() })
                .into_iter()
                .collect();
        }
    }

    const GO: Pause = &|_| true;
    const CLEAR: Drawn = Drawn { kind: TaskbarLookKind::Clear, color: 0x4000_0000, line: true };
    const OPAQUE: Drawn = Drawn { kind: TaskbarLookKind::Opaque, color: 0xFF20_2020, line: true };

    /// Clear on the desktop, opaque while a window is maximized.
    fn settings() -> TaskbarSettings {
        let look =
            |enabled, drawn: Drawn| TaskbarStateLook { enabled, kind: drawn.kind, color: drawn.color, line: drawn.line, use_accent: false };
        TaskbarSettings::default()
            .with_state(TaskbarState::Desktop, |_| look(true, CLEAR))
            .with_state(TaskbarState::MaximizedWindow, |_| look(true, OPAQUE))
    }

    fn write(global: Drawn, entries: &[(isize, Drawn)]) -> Step {
        Step::Write { resting: CLEAR, global, rules: 0, entries: entries.to_vec() }
    }

    #[test]
    fn a_look_loads_the_helper_once_and_writes_only_changes() {
        let shell = Shell::new();
        let mut painter = Painter::new(shell.clone());
        assert!(painter.apply(&settings(), true, GO));
        assert_eq!(shell.steps(), [write(CLEAR, &[]), Step::Load]);
        // Nothing changed.
        assert!(!painter.apply(&settings(), false, GO));
        assert_eq!(shell.steps(), []);
        // A window maximized on the second display: that taskbar alone changes.
        shell.maximize_on(Some(20));
        assert!(painter.apply(&settings(), false, GO));
        assert_eq!(shell.steps(), [write(CLEAR, &[(1, CLEAR), (2, OPAQUE)]), Step::Signal]);
        shell.maximize_on(None);
        assert!(painter.apply(&settings(), false, GO));
        assert_eq!(shell.steps(), [write(CLEAR, &[]), Step::Signal]);
        // Quitting in the Desktop look leaves everything as it is.
        painter.leave(&settings());
        assert_eq!(shell.steps(), []);
    }

    #[test]
    fn quitting_leaves_the_desktop_look() {
        let shell = Shell::new();
        shell.maximize_on(Some(20));
        let mut painter = Painter::new(shell.clone());
        painter.apply(&settings(), true, GO);
        shell.steps();
        painter.leave(&settings());
        assert_eq!(shell.steps(), [write(CLEAR, &[]), Step::Signal]);
        // Nothing was ever drawn.
        painter.leave(&settings());
        assert_eq!(shell.steps(), []);
    }

    #[test]
    fn taskbars_it_cannot_tell_apart_show_the_strongest_look() {
        let shell = Shell::new();
        shell.maximize_on(Some(20));
        lock(&shell.0).status.windows = Some(1);
        let mut painter = Painter::new(shell.clone());
        let entries = [(1, CLEAR), (2, OPAQUE)];
        painter.apply(&settings(), true, GO);
        assert_eq!(shell.steps(), [write(CLEAR, &entries), Step::Load, write(OPAQUE, &entries), Step::Signal]);
        // Remembered for these taskbars, checked again for others.
        assert!(!painter.apply(&settings(), false, GO));
        lock(&shell.0).status.windows = Some(3);
        lock(&shell.0).desktop.taskbars.push(TaskbarWindow { window: 3, monitor: 30 });
        painter.apply(&settings(), false, GO);
        assert_eq!(shell.steps(), [write(CLEAR, &[(1, CLEAR), (2, OPAQUE), (3, CLEAR)]), Step::Signal]);
        // A background outside the taskbars (targets 5, mapped 4) does not matter.
        assert_eq!(painter.apart, Some(((7, vec![1, 2, 3]), true)));
    }

    #[test]
    fn helpers_from_before_an_update_are_set_back() {
        let shell = Shell::new();
        lock(&shell.0).others = true;
        let mut painter = Painter::new(shell.clone());
        // Even when nothing is configured: the old one may still be drawing.
        assert!(painter.needed(&TaskbarSettings::default()));
        painter.apply(&TaskbarSettings::default(), true, GO);
        assert_eq!(
            shell.steps(),
            [Step::Retire, Step::Write { resting: Drawn::WINDOWS, global: Drawn::WINDOWS, rules: 0, entries: vec![] }]
        );
        painter.apply(&settings(), true, GO);
        assert_eq!(shell.steps(), [write(CLEAR, &[]), Step::Load]);
        // Explorer restarted.
        {
            let mut fake = lock(&shell.0);
            (fake.tray, fake.loaded, fake.others) = (Some((70, 80)), false, true);
        }
        painter.apply(&settings(), true, GO);
        assert_eq!(shell.steps(), [Step::Retire, write(CLEAR, &[]), Step::Load]);
    }

    #[test]
    fn problems_are_kept_until_a_confirmed_pass() {
        let shell = Shell::new();
        lock(&shell.0).load = Some(Failed::Problem("No.".into()));
        let mut painter = Painter::new(shell.clone());
        assert!(painter.apply(&settings(), true, GO));
        assert_eq!(painter.problem.as_deref(), Some("No."));
        // Loading works on a later pass.
        shell.maximize_on(Some(20));
        painter.apply(&settings(), false, GO);
        assert_eq!(painter.problem, None);

        let details = settings().with_tweak(catalog::tweak("iconsize").unwrap(), 1);
        lock(&shell.0).confirmed = Confirmed { details: Some("Not all.".into()), ..Default::default() };
        painter.apply(&details, true, GO);
        lock(&shell.0).confirmed = Confirmed::default();
        shell.maximize_on(None);
        painter.apply(&details, false, GO);
        assert_eq!(painter.details_problem.as_deref(), Some("Not all."), "a window change does not hide it");
        painter.apply(&details, true, GO);
        assert_eq!(painter.details_problem, None);

        lock(&shell.0).tray = None;
        painter.apply(&settings(), true, GO);
        assert_eq!(painter.problem.as_deref(), Some("The taskbar isn't running."));
        painter.apply(&TaskbarSettings::default(), true, GO);
        assert_eq!(painter.problem, None);
        // Quitting while the helper starts is not a problem.
        lock(&shell.0).tray = Some((9, 9));
        lock(&shell.0).loaded = false;
        assert!(!painter.apply(&settings(), true, &|_| false));
        assert_eq!(painter.problem, None);
    }

    #[test]
    fn notes_go_where_they_belong() {
        let details = TaskbarSettings::default().with_tweak(catalog::tweak("clock").unwrap(), 1);
        let status = TaskbarStatus { supported: true, problem: Some("P".into()), details_problem: Some("D".into()), ..Default::default() };
        assert_eq!((status.look_note(&settings()), status.details_note(&settings())), (Some("P"), None));
        assert_eq!((status.look_note(&details), status.details_note(&details)), (None, Some("P")));
        let both = settings().with_tweak(catalog::tweak("clock").unwrap(), 1);
        assert_eq!((status.look_note(&both), status.details_note(&both)), (Some("P"), Some("D")));
        let old = TaskbarStatus { supported: false, ..status.clone() };
        assert_eq!((old.look_note(&both), old.details_note(&both), old.usable()), (Some("Needs Windows 11."), None, false));
        let missing = TaskbarStatus { unavailable: Some("Not available on this PC."), ..status };
        assert_eq!((missing.look_note(&both), missing.usable()), (Some("Not available on this PC."), false));
    }

    #[test]
    fn the_service_follows_its_settings() {
        let shell = Shell::new();
        let (theirs, calls, scrolling) = (shell.clone(), Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(vec![])));
        let (count, switches) = (calls.clone(), scrolling.clone());
        let service = TaskbarService::with(
            TaskbarSettings::default(),
            TaskbarStatus { supported: true, ..Default::default() },
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
            move || theirs,
            move |on| {
                lock(&switches).push(on);
                !on
            },
        );
        let wait = |what: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !what() {
                assert!(Instant::now() < end, "timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // Nothing configured and no helper: nothing is written.
        wait(&|| !lock(&scrolling).is_empty());
        assert_eq!(shell.steps(), []);

        shell.maximize_on(Some(20));
        service.apply(TaskbarSettings { scroll_volume: true, ..settings() });
        wait(&|| service.snapshot().scroll_volume_problem.is_some() && lock(&shell.0).loaded && !service.snapshot().busy);
        assert_eq!(shell.steps(), [write(CLEAR, &[(1, CLEAR), (2, OPAQUE)]), Step::Load]);
        assert!(calls.load(Ordering::Relaxed) > 0);
        service.apply(TaskbarSettings { scroll_volume: true, ..settings() });
        drop(service);
        assert_eq!(shell.steps(), [write(CLEAR, &[]), Step::Signal]);
    }

    #[test]
    fn a_late_answer_takes_the_problem_away() {
        let shell = Shell::new();
        let late = Confirmed { look: Some("No answer.".into()), late: true, ..Default::default() };
        lock(&shell.0).confirmed = late;
        let world = shell.clone();
        let supported = TaskbarStatus { supported: true, ..Default::default() };
        let service = TaskbarService::with(settings(), supported, Arc::new(|| {}), move || world, |_| true);
        let wait = |problem: Option<&str>| {
            let end = Instant::now() + Duration::from_secs(10);
            while service.snapshot().problem.as_deref() != problem || service.snapshot().busy {
                assert!(Instant::now() < end, "timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(Some("No answer."));
        shell.steps();
        // Nothing is written while there's still none.
        std::thread::sleep(LATE * 3);
        assert_eq!(shell.steps(), []);
        lock(&shell.0).confirmed = Confirmed::default();
        wait(None);
        assert_eq!(shell.steps(), [write(CLEAR, &[]), Step::Signal]);
        // And not again.
        std::thread::sleep(LATE * 3);
        assert_eq!(shell.steps(), []);
    }

    #[test]
    fn nothing_runs_where_it_cannot_work() {
        let service = TaskbarService::with(
            settings(),
            TaskbarStatus::default(),
            Arc::new(|| {}),
            || -> Shell { panic!("not usable here") },
            |_| true,
        );
        service.try_again();
        assert_eq!(service.snapshot().look_note(&settings()), Some("Needs Windows 11."));
        drop(service);
    }
}

//! What every page can reach: settings, notices, and the services that keep running when the window is closed.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use soltex_audio::Audio;
use soltex_cooling::{CoolingParts, CoolingService, CoolingSettings, CoolingSnapshot, HelperSetup, WindowsHelperSetup};
use soltex_customize::{ChangeEngine, DriftMemory, DriftWatcher, PolicyFinding, RestartReminder, SystemChanges, windows_description};
use soltex_system::{Detail, Monitor, PcFacts, ProtectionSnapshot, Readings, Security, Severity, Watch};
use soltex_taskbar::{TaskbarService, TaskbarSettings, TaskbarStatus};
use soltex_tools::{DarkModeSchedule, DarkModeSettings, ToolsCallbacks, ToolsService, ToolsSettings, ToolsSnapshot, WindowsTheme};
use soltex_ui::Tone;

use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::hub::{Event, Hub, lock};
use crate::pages::Administrator;
use crate::settings::{ACCENT, COOLING, DARK_MODE_SCHEDULE, Destination, Key, REPORTED_DRIFT, Store, WELCOME_SHOWN};

const MAXIMUM_EVENTS: usize = 200;
/// What version 1.0 called its one taskbar look.
pub const RETIRED_TASKBAR: [&str; 4] = ["TaskbarLook", "TaskbarColor", "TaskbarLine", "TaskbarMaximizedLook"];
const SEPARATE: &str = "Not available while running with a separate profile folder.";

/// Something the person may want to look up later (Settings, Recent events).
#[derive(Clone)]
pub struct Notice {
    pub time: String,
    pub tone: Tone,
    pub area: String,
    pub text: String,
}

pub type Action = Arc<dyn Fn(&Arc<App>) + Send + Sync>;

/// The message at the top of the window until it is answered or closed.
#[derive(Clone)]
pub struct Banner {
    pub tone: Tone,
    pub text: String,
    pub action: Option<(String, Action)>,
    /// Runs when the message is closed instead.
    pub dismissed: Option<Action>,
}

pub struct App {
    pub hub: Arc<Hub>,
    pub settings: Store,
    /// `%LOCALAPPDATA%\Soltex`, or the folder given with `--profile-dir`.
    pub data: PathBuf,
    /// Running with a separate data folder: nothing outside it is set up on its own.
    pub separate: bool,
    /// The open window, or 0. Windows dialogs belong to it.
    pub window: AtomicIsize,
    events: Mutex<VecDeque<Notice>>,
    banner: Mutex<Option<Banner>>,
    changes: OnceLock<Result<Arc<ChangeEngine>, String>>,
    administrator: OnceLock<Arc<dyn Administrator>>,
    system_changes: OnceLock<Arc<SystemChanges>>,
    /// How often the administrator helper has run.
    administrator_runs: Arc<AtomicU64>,
    /// How often something other than the open page changed Windows settings.
    changed_elsewhere: AtomicU64,
    drift: Mutex<Option<Arc<DriftWatcher>>>,
    /// Whether a change waits for File Explorer to restart, on any page.
    pub explorer: Arc<RestartReminder>,
    audio: Mutex<Option<Arc<Audio>>>,
    monitor: Mutex<Option<Monitor>>,
    security: Mutex<Option<Arc<Security>>>,
    cooling: Mutex<Option<Arc<CoolingService>>>,
    cooling_helper: OnceLock<Arc<dyn HelperSetup>>,
    tools: Mutex<Option<Arc<ToolsService>>>,
    dark_mode: Mutex<Option<DarkModeSchedule>>,
    notifications: OnceLock<Speaker>,
    /// What the pages show in tests, where nothing reads this PC.
    #[cfg(test)]
    pub made_up: Mutex<MadeUp>,
    taskbar: Mutex<Option<TaskbarService>>,
    /// Shown while the taskbar service isn't running.
    pub taskbar_off: Mutex<TaskbarStatus>,
}

#[cfg(test)]
#[derive(Default)]
pub struct MadeUp {
    pub readings: Readings,
    pub protection: ProtectionSnapshot,
    pub policies: Vec<PolicyFinding>,
    pub cooling: CoolingSnapshot,
    pub tools: ToolsSnapshot,
    /// What the next file dialog answers.
    pub picked: Vec<PathBuf>,
}

/// Shows a Windows notification: a title and a line.
type Speaker = Box<dyn Fn(&str, &str) + Send + Sync>;

/// What the settings file remembers for the watcher.
struct Memory(Weak<App>);

impl DriftMemory for Memory {
    fn reported(&self) -> Option<String> {
        self.0.upgrade().and_then(|app| app.settings.get(&REPORTED_DRIFT))
    }
    fn set_reported(&self, ids: Option<String>) {
        if let Some(app) = self.0.upgrade() {
            app.settings.set_quietly(&REPORTED_DRIFT, ids);
        }
    }
    fn dark_mode_schedule(&self) -> bool {
        self.0.upgrade().is_some_and(|app| app.settings.get(&DARK_MODE_SCHEDULE))
    }
}

impl App {
    pub fn new(hub: Arc<Hub>, data: PathBuf, separate: bool) -> Self {
        let settings = Store::open(data.join("Settings").join("app-settings-v1.json"));
        let taskbar_off = TaskbarStatus { supported: true, unavailable: separate.then_some(SEPARATE), ..TaskbarStatus::default() };
        Self {
            hub,
            settings,
            data,
            separate,
            window: AtomicIsize::new(0),
            events: Mutex::default(),
            banner: Mutex::default(),
            changes: OnceLock::new(),
            administrator: OnceLock::new(),
            system_changes: OnceLock::new(),
            administrator_runs: Arc::default(),
            changed_elsewhere: AtomicU64::new(0),
            drift: Mutex::default(),
            explorer: Arc::default(),
            audio: Mutex::default(),
            monitor: Mutex::default(),
            security: Mutex::default(),
            cooling: Mutex::default(),
            cooling_helper: OnceLock::new(),
            tools: Mutex::default(),
            dark_mode: Mutex::default(),
            notifications: OnceLock::new(),
            #[cfg(test)]
            made_up: Mutex::default(),
            taskbar: Mutex::default(),
            taskbar_off: Mutex::new(taskbar_off),
        }
    }

    /// Starts what runs in the background, window or not.
    pub fn start(self: &Arc<Self>) {
        self.use_changes(ChangeEngine::open(&self.data).map(Arc::new).map_err(|error| error.to_string()));
        let (runs, hub) = (Arc::clone(&self.administrator_runs), Arc::clone(&self.hub));
        let ran = move || {
            runs.fetch_add(1, Ordering::Relaxed);
            hub.send(Event::Refresh);
        };
        let system = Arc::new(SystemChanges::new(&self.data, self.separate, Arc::new(ran)));
        self.use_administrator(Arc::clone(&system) as Arc<dyn Administrator>);
        let _ = self.system_changes.set(Arc::clone(&system));
        if let Some(engine) = self.changes() {
            let app = Arc::downgrade(self);
            let found = move || {
                if let Some(app) = app.upgrade() {
                    app.offer_to_put_back();
                }
            };
            let memory = Arc::new(Memory(Arc::downgrade(self)));
            *lock(&self.drift) = Some(Arc::new(DriftWatcher::start(Arc::clone(engine), system, memory, Arc::new(found))));
        }
        let hub = Arc::clone(&self.hub);
        self.use_audio(Audio::new(&self.data.join("Audio"), Arc::new(move || hub.send(Event::Refresh))));
        *lock(&self.monitor) = Some(Monitor::new(self.refresher()));
        let app = Arc::downgrade(self);
        let report = move |notice: soltex_system::Notice| {
            let Some(app) = app.upgrade() else { return };
            match notice.severity {
                Severity::Information => app.log(Tone::Info, notice.area, notice.text),
                Severity::Caution => app.show(Tone::Warn, notice.area, notice.text),
                Severity::Critical => app.show(Tone::Bad, notice.area, notice.text),
            }
        };
        self.use_security(Security::start(&self.data, self.separate, self.refresher(), Arc::new(report)));
        self.use_cooling_helper(Arc::new(WindowsHelperSetup::default()));
        match CoolingService::start(CoolingParts::windows(), self.settings.get(&COOLING), self.refresher()) {
            Ok(service) => *lock(&self.cooling) = Some(Arc::new(service)),
            Err(error) => self.show(Tone::Warn, "Cooling", format!("Fan control could not start: {error}")),
        }
        let app = Arc::downgrade(self);
        let message = move |text: &str| {
            if let Some(app) = app.upgrade() {
                app.tell("Tools", text);
            }
        };
        let callbacks = ToolsCallbacks { changed: self.refresher(), message: Arc::new(message) };
        *lock(&self.tools) = Some(Arc::new(ToolsService::start(self.tools_settings(), self.accent(), callbacks)));
        let app = Arc::downgrade(self);
        let switched = move || {
            if let Some(app) = app.upgrade() {
                app.windows_changed();
            }
        };
        *lock(&self.dark_mode) = Some(DarkModeSchedule::start(self.dark_mode(), Arc::new(WindowsTheme), Arc::new(switched)));
        // A separate profile never takes the real taskbar over from the copy that looks after it.
        if !self.separate {
            let hub = Arc::clone(&self.hub);
            let app = Arc::downgrade(self);
            let volume = move |notches| {
                if let Some(app) = app.upgrade() {
                    app.change_volume(notches);
                }
            };
            let service = TaskbarService::start(self.taskbar(), &self.data, Arc::new(move || hub.send(Event::Refresh)), Arc::new(volume));
            *lock(&self.taskbar) = Some(service);
        }
    }

    /// Draws the open window again, from any thread.
    pub fn refresher(&self) -> Arc<dyn Fn() + Send + Sync> {
        let hub = Arc::clone(&self.hub);
        Arc::new(move || hub.send(Event::Refresh))
    }

    pub fn use_changes(&self, engine: Result<Arc<ChangeEngine>, String>) {
        if let Err(error) = &engine {
            self.show(
                Tone::Bad,
                "History",
                format!("The change history could not be opened, so Windows settings can't be changed: {error}"),
            );
        }
        let _ = self.changes.set(engine);
    }

    /// What changes and undoes Windows settings. `None` when its history can't be opened.
    pub fn changes(&self) -> Option<&Arc<ChangeEngine>> {
        self.changes.get()?.as_ref().ok()
    }

    /// The De-Windows items, which need an administrator to change.
    pub fn system_changes(&self) -> Option<&Arc<SystemChanges>> {
        self.system_changes.get()
    }

    /// Windows' settings were changed outside their pages: those read them again.
    pub fn windows_changed(&self) {
        self.changed_elsewhere.fetch_add(1, Ordering::Relaxed);
        self.hub.send(Event::Refresh);
    }

    /// Gives every service what the settings file says now.
    pub fn follow_settings(&self) {
        if let Some(cooling) = self.cooling() {
            cooling.apply(self.settings.get(&COOLING));
        }
        if let Some(tools) = self.tools() {
            tools.apply(self.tools_settings());
            tools.set_accent(self.accent());
        }
        if let Some(schedule) = lock(&self.dark_mode).as_ref() {
            schedule.apply(self.dark_mode());
        }
        if let Some(taskbar) = lock(&self.taskbar).as_ref() {
            taskbar.apply(self.taskbar());
        }
        self.hub.send(Event::SystemLook);
    }

    pub fn use_audio(&self, audio: Audio) {
        *lock(&self.audio) = Some(Arc::new(audio));
    }

    /// Devices, app volumes and Sonar. `None` before [`Self::start`] and while quitting.
    pub fn audio(&self) -> Option<Arc<Audio>> {
        lock(&self.audio).clone()
    }

    /// Keeps this PC's readings coming until the result is dropped. `None` before [`Self::start`].
    pub fn watch(&self, detail: Detail) -> Option<Watch> {
        lock(&self.monitor).as_ref().map(|monitor| monitor.watch(detail))
    }

    pub fn readings(&self) -> Arc<Readings> {
        #[cfg(test)]
        if lock(&self.monitor).is_none() {
            return Arc::new(lock(&self.made_up).readings.clone());
        }
        lock(&self.monitor).as_ref().map(Monitor::snapshot).unwrap_or_default()
    }

    pub fn use_security(&self, security: Security) {
        *lock(&self.security) = Some(Arc::new(security));
    }

    /// Protection, file checks and remote help. `None` before [`Self::start`] and while quitting.
    pub fn security(&self) -> Option<Arc<Security>> {
        lock(&self.security).clone()
    }

    pub fn protection(&self) -> ProtectionSnapshot {
        #[cfg(test)]
        if lock(&self.security).is_none() {
            return lock(&self.made_up).protection.clone();
        }
        self.security().map(|security| security.protection()).unwrap_or_default()
    }

    /// Protection that a policy turned off, read from Windows now.
    pub fn protection_policies(&self) -> Vec<PolicyFinding> {
        #[cfg(test)]
        if lock(&self.security).is_none() {
            return lock(&self.made_up).policies.clone();
        }
        soltex_customize::protection_policies()
    }

    /// The version of Windows, and the PC under it.
    pub fn about_pc(&self) -> (String, PcFacts) {
        #[cfg(test)]
        if lock(&self.monitor).is_none() {
            let processor = "Example 9 9900X \u{B7} 24 logical processors".to_owned();
            return (
                "Windows 11 Pro 25H2 (build 26200.7462)".to_owned(),
                PcFacts { computer: "DESK".to_owned(), processor, memory: Some(64 << 30) },
            );
        }
        (windows_description(), soltex_system::pc_facts())
    }

    /// What drives the fans. `None` before [`Self::start`] and while quitting.
    pub fn cooling(&self) -> Option<Arc<CoolingService>> {
        lock(&self.cooling).clone()
    }

    pub fn cooling_snapshot(&self) -> CoolingSnapshot {
        #[cfg(test)]
        if lock(&self.cooling).is_none() {
            return lock(&self.made_up).cooling.clone();
        }
        self.cooling().map(|cooling| cooling.snapshot()).unwrap_or_default()
    }

    /// Saves the choice and follows it from now on.
    pub fn set_cooling(&self, settings: CoolingSettings) {
        self.set(&COOLING, settings);
        if let Some(cooling) = self.cooling() {
            cooling.apply(self.settings.get(&COOLING));
        }
    }

    pub fn use_cooling_helper(&self, setup: Arc<dyn HelperSetup>) {
        let _ = self.cooling_helper.set(setup);
    }

    pub fn cooling_helper(&self) -> Option<Arc<dyn HelperSetup>> {
        self.cooling_helper.get().cloned()
    }

    /// The shortcuts, zones, remapped keys and keep awake. `None` before [`Self::start`] and while quitting.
    pub fn tools(&self) -> Option<Arc<ToolsService>> {
        lock(&self.tools).clone()
    }

    pub fn tools_snapshot(&self) -> ToolsSnapshot {
        #[cfg(test)]
        if lock(&self.tools).is_none() {
            return lock(&self.made_up).tools;
        }
        self.tools().map(|tools| tools.snapshot()).unwrap_or_default()
    }

    pub fn tools_settings(&self) -> ToolsSettings {
        self.settings.part()
    }

    /// Saves the choice and follows it from now on.
    pub fn set_tools(&self, settings: ToolsSettings) {
        if let Err(error) = self.settings.set_part(&settings, &[]) {
            self.show(Tone::Warn, "Settings", format!("Your choice could not be saved: {error}"));
        }
        if let Some(tools) = self.tools() {
            tools.apply(self.tools_settings());
        }
    }

    /// Light and dark by the time of day.
    pub fn dark_mode(&self) -> DarkModeSettings {
        self.settings.part()
    }

    pub fn set_dark_mode(&self, settings: DarkModeSettings) {
        if let Err(error) = self.settings.set_part(&settings, &[]) {
            self.show(Tone::Warn, "Settings", format!("Your choice could not be saved: {error}"));
        }
        if let Some(schedule) = lock(&self.dark_mode).as_ref() {
            schedule.apply(self.dark_mode());
        }
    }

    /// Why Windows couldn't be switched.
    pub fn dark_mode_problem(&self) -> Option<String> {
        lock(&self.dark_mode).as_ref().and_then(|schedule| schedule.snapshot().problem)
    }

    /// 0xRRGGBB, for what Soltex draws outside its own window.
    fn accent(&self) -> u32 {
        let color = crate::system::accent(&self.settings.get(&ACCENT)).on_dark();
        u32::from_be_bytes([0, color.r(), color.g(), color.b()])
    }

    /// "#RRGGBB", or the name of a preset.
    pub fn set_accent(&self, accent: String) {
        self.set(&ACCENT, accent);
        if let Some(tools) = self.tools() {
            tools.set_accent(self.accent());
        }
    }

    pub fn use_notifications(&self, speaker: impl Fn(&str, &str) + Send + Sync + 'static) {
        let _ = self.notifications.set(Box::new(speaker));
    }

    /// Says something about what was just done outside the window: in the window when that is in front, and as a Windows
    /// notification when it isn't.
    pub fn tell(&self, area: &str, text: &str) {
        let window = self.window.load(Ordering::Relaxed);
        let in_front = window != 0 && unsafe { GetForegroundWindow() }.0 as isize == window;
        match self.notifications.get().filter(|_| !in_front) {
            Some(speaker) => {
                self.log(Tone::Info, area, text);
                speaker("Soltex", text);
            }
            None => self.show(Tone::Good, area, text),
        }
    }

    pub fn use_administrator(&self, administrator: Arc<dyn Administrator>) {
        let _ = self.administrator.set(administrator);
    }

    /// Full De-Windows. `None` before [`Self::start`].
    pub fn administrator(&self) -> Option<Arc<dyn Administrator>> {
        self.administrator.get().cloned()
    }

    pub fn administrator_runs(&self) -> u64 {
        self.administrator_runs.load(Ordering::Relaxed)
    }

    /// Goes up when Windows settings changed without the open page doing it, so that it reads them again.
    pub fn changed_elsewhere(&self) -> u64 {
        self.changed_elsewhere.load(Ordering::Relaxed)
    }

    /// Something Soltex set is different now: offers to put it back. Called from the watcher's thread.
    fn offer_to_put_back(&self) {
        // Never keeps the watcher itself: it can't end on its own thread.
        let Some(report) = lock(&self.drift).as_ref().and_then(|watcher| watcher.snapshot().offer) else { return };
        let text = report.summary();
        let kept = report.clone();
        let put_back: Action = Arc::new(move |app| {
            let report = report.clone();
            app.background("put back", move |app| {
                let Some(watcher) = lock(&app.drift).clone() else { return };
                let result = watcher.put_back(&report);
                app.changed_elsewhere.fetch_add(1, Ordering::Relaxed);
                app.show(if result.succeeded() { Tone::Good } else { Tone::Warn }, "Windows settings", result.message);
            });
        });
        let leave: Action = Arc::new(move |app| {
            if let Some(watcher) = &*lock(&app.drift) {
                watcher.dismiss(&kept);
            }
        });
        *lock(&self.banner) =
            Some(Banner { tone: Tone::Info, text: text.clone(), action: Some(("Put back".to_owned(), put_back)), dismissed: Some(leave) });
        self.log(Tone::Info, "Windows settings", text);
    }

    /// Runs `work` on another thread.
    pub fn background(self: &Arc<Self>, name: &str, work: impl FnOnce(&Arc<Self>) + Send + 'static) {
        let app = Arc::clone(self);
        if let Err(error) = std::thread::Builder::new().name(name.to_owned()).spawn(move || work(&app)) {
            self.show(Tone::Bad, "Soltex", format!("Windows could not start this: {error}"));
        }
    }

    pub fn taskbar(&self) -> TaskbarSettings {
        self.settings.part()
    }

    pub fn set_taskbar(&self, settings: TaskbarSettings) {
        if let Err(error) = self.settings.set_part(&settings, &RETIRED_TASKBAR) {
            self.show(Tone::Warn, "Taskbar", format!("Your change could not be saved: {error}"));
        }
        if let Some(service) = &*lock(&self.taskbar) {
            service.apply(settings);
        }
        self.hub.send(Event::Refresh);
    }

    pub fn taskbar_status(&self) -> TaskbarStatus {
        lock(&self.taskbar).as_ref().map_or_else(|| lock(&self.taskbar_off).clone(), TaskbarService::snapshot)
    }

    pub fn try_taskbar_again(&self) {
        if let Some(service) = &*lock(&self.taskbar) {
            service.try_again();
        }
    }

    /// The mouse wheel turned over the taskbar.
    fn change_volume(&self, notches: i32) {
        crate::system::press_volume_keys(notches);
    }

    /// The first message: what went wrong with the saved settings, or a welcome the first time.
    pub fn welcome(&self) {
        if let Some((problem, copy)) = self.settings.problem() {
            let action =
                copy.map(|path| -> (&str, Action) { ("Show copy", Arc::new(move |_: &Arc<App>| _ = crate::system::show_file(&path))) });
            self.offer(Tone::Warn, "Settings", problem, action);
        } else if !self.settings.get(&WELCOME_SHOWN) {
            self.show(
                Tone::Info,
                "Welcome",
                "Nothing in Windows changes until you turn it on, and History can undo it. Press Ctrl+K to find any setting.",
            );
            self.settings.set_quietly(&WELCOME_SHOWN, true);
        }
    }

    /// Whether quitting may go ahead now.
    pub fn may_quit(&self) -> bool {
        true
    }

    /// Ends what runs in the background.
    pub fn stop(&self) {
        // Taken out first: ending a service waits for its thread, which may be asking for this lock.
        let watcher = lock(&self.drift).take();
        drop(watcher);
        let taskbar = lock(&self.taskbar).take();
        drop(taskbar);
        let audio = lock(&self.audio).take();
        drop(audio);
        let schedule = lock(&self.dark_mode).take();
        drop(schedule);
        let tools = lock(&self.tools).take();
        drop(tools);
        let cooling = lock(&self.cooling).take();
        drop(cooling);
        let security = lock(&self.security).take();
        drop(security);
        let monitor = lock(&self.monitor).take();
        drop(monitor);
    }

    pub fn crash_folder(&self) -> PathBuf {
        self.data.join("logs").join("crash")
    }

    /// Saves a setting; a failure is shown instead of returned.
    pub fn set<T: serde::Serialize>(&self, key: &Key<T>, value: T) {
        if let Err(error) = self.settings.set(key, value) {
            self.show(Tone::Warn, "Settings", format!("Your change could not be saved: {error}"));
        }
        self.hub.send(Event::Refresh);
    }

    /// Adds to Recent events without interrupting.
    pub fn log(&self, tone: Tone, area: &str, text: impl Into<String>) {
        let mut events = lock(&self.events);
        events.push_front(Notice { time: crate::system::time_now(), tone, area: area.to_owned(), text: text.into() });
        events.truncate(MAXIMUM_EVENTS);
        drop(events);
        self.hub.send(Event::Refresh);
    }

    /// Shows a message at the top of the window, and adds it to Recent events.
    pub fn show(&self, tone: Tone, area: &str, text: impl Into<String>) {
        self.offer(tone, area, text, None);
    }

    /// As [`Self::show`], with a button.
    pub fn offer(&self, tone: Tone, area: &str, text: impl Into<String>, action: Option<(&str, Action)>) {
        let text = text.into();
        *lock(&self.banner) =
            Some(Banner { tone, text: text.clone(), action: action.map(|(label, run)| (label.to_owned(), run)), dismissed: None });
        self.log(tone, area, text);
    }

    pub fn banner(&self) -> Option<Banner> {
        lock(&self.banner).clone()
    }

    pub fn close_banner(&self) {
        *lock(&self.banner) = None;
    }

    pub fn events(&self) -> Vec<Notice> {
        lock(&self.events).iter().cloned().collect()
    }

    pub fn go(&self, page: Destination, anchor: Option<&str>) {
        self.hub.send(Event::Go(page, anchor.map(str::to_owned)));
    }
}

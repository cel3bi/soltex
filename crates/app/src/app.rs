//! What every page can reach: settings, notices, and the services that keep running when the window is closed.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use soltex_audio::Audio;
use soltex_audio::devices::Direction;
use soltex_cooling::{CoolingParts, CoolingService, CoolingSettings, CoolingSnapshot, HelperSetup, WindowsHelperSetup};
use soltex_customize::{ChangeEngine, DriftMemory, DriftWatcher, PolicyFinding, RestartReminder, SystemChanges, windows_description};
use soltex_desktop::{
    DesktopCallbacks, DesktopLook, DesktopMode, DesktopService, DesktopSettings, DesktopStatus, DesktopWidgetKind,
    Readings as DesktopReadings,
};
pub use soltex_engine::host::AudioService as Channels;
use soltex_engine::host::{AudioProfile, HostProgram, PROFILE_FILE, load_profile};
use soltex_system::{Detail, Monitor, PcFacts, ProtectionSnapshot, Readings, Security, Severity, Watch};
use soltex_taskbar::{TaskbarService, TaskbarSettings, TaskbarStatus};
use soltex_tools::{DarkModeSchedule, DarkModeSettings, ToolsCallbacks, ToolsService, ToolsSettings, ToolsSnapshot, WindowsTheme};
use soltex_ui::{Mode, Tone};

use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::args;
use crate::hub::{Event, Hub, lock};
use crate::pages::Administrator;
use crate::settings::{ACCENT, CONFIRM_QUIT, COOLING, DARK_MODE_SCHEDULE, Key, REPORTED_DRIFT, Store, WELCOME_SHOWN};
use crate::shortcuts::Favorites;
use crate::vigil::Vigil;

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
    /// Soltex's own channels and microphone, which run in a process of their own.
    channels: Mutex<Option<Arc<Channels>>>,
    desktop: Mutex<Option<Arc<DesktopService>>>,
    /// Readings for the widgets, while one shows them.
    desktop_readings: Mutex<Option<Watch>>,
    /// Ctrl + Alt + 1 and 2 for Sonar's favorite outputs.
    shortcuts: Mutex<Option<Favorites>>,
    /// The question before quitting is open.
    asks_to_quit: AtomicBool,
    /// The person answered it.
    quits_for_sure: AtomicBool,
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
    pub(crate) vigil: Vigil,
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
    pub vigil: crate::vigil::MadeUp,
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
            channels: Mutex::default(),
            desktop: Mutex::default(),
            desktop_readings: Mutex::default(),
            shortcuts: Mutex::default(),
            asks_to_quit: AtomicBool::new(false),
            quits_for_sure: AtomicBool::new(false),
            monitor: Mutex::default(),
            security: Mutex::default(),
            cooling: Mutex::default(),
            cooling_helper: OnceLock::new(),
            tools: Mutex::default(),
            dark_mode: Mutex::default(),
            notifications: OnceLock::new(),
            #[cfg(test)]
            made_up: Mutex::default(),
            vigil: Vigil::default(),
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
        if self.audio().is_some_and(|audio| audio.sonar().snapshot().preferences.shortcuts) {
            self.use_shortcuts(true);
        }
        // Costs a thread; the process with the sound starts with the first use.
        if let Ok(path) = std::env::current_exe() {
            let program = HostProgram { path, arguments: vec![args::AUDIO_HOST.to_owned()] };
            self.use_channels(Channels::new(self.data.join("Audio").join("Independent"), program, self.refresher()));
        }
        *lock(&self.monitor) = Some(Monitor::new(self.refresher()));
        self.start_desktop();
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
        let parts = if self.separate { CoolingParts::windows_only_read() } else { CoolingParts::windows() };
        match CoolingService::start(parts, self.cooling_settings(), self.refresher()) {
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
        self.start_vigil();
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
            cooling.apply(self.cooling_settings());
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
        self.show_desktop();
        self.follow_look();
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

    /// The service that drives the fans. `None` before [`Self::start`] and while quitting.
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
            cooling.apply(self.cooling_settings());
        }
    }

    /// What drives the fans. A separate profile leaves them to the installed copy.
    fn cooling_settings(&self) -> CoolingSettings {
        let settings = self.settings.get(&COOLING);
        if self.separate { settings.only_read() } else { settings }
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

    pub fn desktop(&self) -> DesktopSettings {
        self.settings.part()
    }

    /// Saves and shows groups, widgets and the video wallpaper.
    pub fn set_desktop(&self, settings: DesktopSettings) {
        if let Err(error) = self.settings.set_part(&settings, &[]) {
            self.show(Tone::Warn, "Desktop", format!("Your choice could not be saved: {error}"));
        }
        self.show_desktop();
    }

    /// The desktop as the settings have it, after an edit there could not be saved too.
    fn show_desktop(&self) {
        let settings = self.desktop();
        let measured = [DesktopWidgetKind::System, DesktopWidgetKind::Network].into_iter().any(|kind| settings.widgets.shows(kind));
        let watch = if measured { self.watch(Detail::Totals) } else { None };
        *lock(&self.desktop_readings) = watch;
        let service = lock(&self.desktop).clone();
        if let Some(service) = service {
            service.apply(settings);
        }
    }

    pub fn desktop_status(&self) -> DesktopStatus {
        let service = lock(&self.desktop).clone();
        service.map_or_else(DesktopStatus::default, |service| service.snapshot())
    }

    pub fn retry_desktop(&self) {
        let service = lock(&self.desktop).clone();
        if let Some(service) = service {
            service.try_again();
        }
    }

    fn start_desktop(self: &Arc<Self>) {
        let app = Arc::downgrade(self);
        let edited = move |settings: DesktopSettings| {
            let Some(app) = app.upgrade() else { return };
            if let Err(error) = app.settings.set_part(&settings, &[]) {
                app.tell_problem("Desktop", &format!("What you changed on the desktop could not be saved: {error}"));
                app.show_desktop();
            }
            app.hub.send(Event::Refresh);
        };
        let app = Arc::downgrade(self);
        let readings = move || {
            let Some(readings) = app.upgrade().map(|app| app.readings()) else { return DesktopReadings::default() };
            let network = readings.network.as_ref();
            DesktopReadings {
                cpu_percent: readings.cpu,
                memory_percent: readings
                    .memory
                    .filter(|memory| memory.total > 0)
                    .map(|memory| memory.used as f64 * 100.0 / memory.total as f64),
                received_per_second: network.map(|network| network.download as f64),
                sent_per_second: network.map(|network| network.upload as f64),
            }
        };
        let callbacks = DesktopCallbacks { changed: self.refresher(), edited: Arc::new(edited), readings: Arc::new(readings) };
        let service = DesktopService::start(self.desktop(), self.desktop_look(), callbacks);
        *lock(&self.desktop) = Some(Arc::new(service));
        self.show_desktop();
    }

    fn desktop_look(&self) -> DesktopLook {
        let look = crate::system::look(&self.settings);
        let (mode, color) = match look.mode {
            Mode::Light => (DesktopMode::Light, look.accent.on_light()),
            Mode::Dark => (DesktopMode::Dark, look.accent.on_dark()),
            Mode::HighContrast => (DesktopMode::HighContrast, look.accent.on_dark()),
        };
        DesktopLook { mode, accent: u32::from_be_bytes([0, color.r(), color.g(), color.b()]), ..DesktopLook::default() }
    }

    /// Windows or the person changed colours. What Soltex draws outside its window follows.
    pub fn follow_look(&self) {
        let service = lock(&self.desktop).clone();
        if let Some(service) = service {
            service.set_look(self.desktop_look());
        }
        if let Some(tools) = self.tools() {
            tools.set_accent(self.accent());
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
        self.follow_look();
    }

    pub fn use_notifications(&self, speaker: impl Fn(&str, &str) + Send + Sync + 'static) {
        let _ = self.notifications.set(Box::new(speaker));
    }

    /// Says something about what was just done outside the window: in the window when that is in front, and as a Windows
    /// notification when it isn't.
    pub fn tell(&self, area: &str, text: &str) {
        self.tell_as(Tone::Good, area, text);
    }

    /// As [`Self::tell`], for something that did not work.
    pub fn tell_problem(&self, area: &str, text: &str) {
        self.tell_as(Tone::Warn, area, text);
    }

    fn tell_as(&self, tone: Tone, area: &str, text: &str) {
        let window = self.window.load(Ordering::Relaxed);
        let in_front = window != 0 && unsafe { GetForegroundWindow() }.0 as isize == window;
        match self.notifications.get().filter(|_| !in_front) {
            Some(speaker) => {
                self.log(if tone == Tone::Good { Tone::Info } else { tone }, area, text);
                speaker("Soltex", text);
            }
            None => self.show(tone, area, text),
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

    pub fn use_channels(&self, channels: Channels) {
        *lock(&self.channels) = Some(Arc::new(channels));
    }

    /// Soltex's own channels and microphone.
    pub fn channels(&self) -> Option<Arc<Channels>> {
        lock(&self.channels).clone()
    }

    /// Sound goes through Soltex now, and stops when it quits.
    pub fn audio_runs(&self) -> bool {
        self.channels().is_some_and(|channels| channels.view().host.as_ref().is_some_and(|host| host.start_requested || host.running))
    }

    /// The settings of Soltex's own channels, once the engine answered or somebody set them up before.
    pub fn audio_profile(&self) -> Option<AudioProfile> {
        let view = self.channels()?.view();
        if view.host.is_some() {
            return Some(view.profile.clone());
        }
        load_profile(&self.data.join("Audio").join("Independent").join(PROFILE_FILE)).ok().flatten()
    }

    /// Turns the shortcuts for Sonar's favorite outputs on or off.
    pub fn use_shortcuts(self: &Arc<Self>, on: bool) {
        // Tests must not take keys away from this PC.
        if cfg!(test) || on == lock(&self.shortcuts).is_some() {
            return;
        }
        if !on {
            *lock(&self.shortcuts) = None;
            return;
        }
        let app = Arc::downgrade(self);
        let press = move |index| {
            let Some(app) = app.upgrade() else { return };
            app.background("favorite output", move |app| {
                if let Some(Err(error)) = app.audio().map(|audio| audio.sonar().use_favorite(index).wait()) {
                    app.tell_problem("Audio", &error.to_string());
                }
            });
        };
        let Some((favorites, taken)) = Favorites::start(press) else { return };
        *lock(&self.shortcuts) = Some(favorites);
        if let Some(index) = taken.first() {
            let text = format!("Another program already uses Ctrl + Alt + {}, so it won't switch the output.", index + 1);
            self.show(Tone::Warn, "Audio", text);
        }
    }

    /// Turns the channels on when at least one was set up.
    pub fn start_channels(&self) {
        let used = self.audio_profile().is_some_and(|profile| profile.channels.iter().any(|channel| channel.enabled));
        if let Some(channels) = self.channels().filter(|_| used) {
            channels.start();
        }
    }

    /// Sends Windows' sound, and Soltex's channels with it, to another output.
    pub fn play_through(self: &Arc<Self>, id: &str) {
        let Some(audio) = self.audio() else { return };
        let id = id.to_owned();
        self.background("audio output", move |app| match audio.choose(Direction::Output, &id).wait() {
            Ok(chosen) => app.follow_output(&chosen.id),
            Err(error) => app.tell_problem("Audio", &error.to_string()),
        });
    }

    /// Soltex's channels go where the person just sent Windows' sound.
    pub fn follow_output(&self, id: &str) {
        if let Some(channels) = self.channels()
            && let Err(error) = channels.follow_output(id)
        {
            self.show(Tone::Warn, "Audio", error.to_string());
        }
    }

    /// Whether quitting may go ahead now. If not, the window has a question to show. `told` is for setup, which said
    /// already that it closes the app.
    pub fn may_quit(&self, told: bool) -> bool {
        let goes = told || self.quits_for_sure.load(Ordering::Relaxed) || !self.audio_runs() || !self.settings.get(&CONFIRM_QUIT);
        self.asks_to_quit.store(!goes, Ordering::Relaxed);
        goes
    }

    pub fn asks_to_quit(&self) -> bool {
        self.asks_to_quit.load(Ordering::Relaxed)
    }

    pub fn answer_quit(&self, quit: bool) {
        self.asks_to_quit.store(false, Ordering::Relaxed);
        if quit {
            self.quits_for_sure.store(true, Ordering::Relaxed);
            self.hub.send(Event::Quit(None));
        }
    }

    /// Ends what runs in the background.
    pub fn stop(&self) {
        // Taken out first: ending a service waits for its thread, which may be asking for this lock.
        let watcher = lock(&self.drift).take();
        drop(watcher);
        let taskbar = lock(&self.taskbar).take();
        drop(taskbar);
        self.stop_vigil();
        *lock(&self.shortcuts) = None;
        // Taken first: what the service still has to say needs the lock.
        let desktop = lock(&self.desktop).take();
        drop(desktop);
        *lock(&self.desktop_readings) = None;
        // The engine fades out. One that hangs is not waited for: it ends by itself once this process is gone.
        if let Some(channels) = lock(&self.channels).take() {
            let (done, ended) = std::sync::mpsc::channel();
            let end = move || {
                drop(channels);
                let _ = done.send(());
            };
            if std::thread::Builder::new().name("audio end".into()).spawn(end).is_ok() {
                let _ = ended.recv_timeout(Duration::from_secs(8));
            }
        }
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
}

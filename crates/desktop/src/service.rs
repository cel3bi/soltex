//! Groups, widgets and the video wallpaper, from start until dropped.
//!
//! Two threads do the work, each there only while it has something to show: one for the boxes ([`crate::desk`]) and one
//! for the video ([`crate::wallpaper`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::look::DesktopLook;
use crate::model::{DesktopSettings, Edit};
use crate::wallpaper::{self, WallpaperStatus};
use crate::{desk, items};

/// What the widgets show; `None` for what isn't known.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Readings {
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    /// Bytes a second.
    pub received_per_second: Option<f64>,
    pub sent_per_second: Option<f64>,
}

/// What the service calls. They come from its own threads, never while it holds a lock.
#[derive(Clone)]
pub struct DesktopCallbacks {
    /// [`DesktopService::snapshot`] gives something new.
    pub changed: Arc<dyn Fn() + Send + Sync>,
    /// The person changed something on the desktop: save these settings. May take its time; changes made meanwhile come
    /// together in the next call. Must not wait for the thread that drops the service.
    pub edited: Arc<dyn Fn(DesktopSettings) + Send + Sync>,
    /// The latest readings, asked for every two seconds while a widget shows them. Must return at once.
    pub readings: Arc<dyn Fn() -> Readings + Send + Sync>,
}

/// Why a group can't show its folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupProblem {
    pub id: String,
    pub problem: &'static str,
}

/// What the Desktop page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopStatus {
    /// The settings in use, with what was changed on the desktop itself.
    pub settings: DesktopSettings,
    pub wallpaper: WallpaperStatus,
    /// It stands still: a window covers it, the PC is locked, or power is short.
    pub wallpaper_paused: bool,
    pub groups: Vec<GroupProblem>,
    /// Why no group or widget is shown.
    pub problem: Option<String>,
}

impl DesktopStatus {
    pub fn group_problem(&self, id: &str) -> Option<&'static str> {
        self.groups.iter().find(|group| group.id == id).map(|group| group.problem)
    }

    /// Everything that is wrong, in plain words.
    pub fn problems(&self) -> Vec<String> {
        let title =
            |problem: &GroupProblem| self.settings.groups.get(&problem.id).map(|group| format!("{}: {}", group.title, problem.problem));
        let wallpaper = self.wallpaper.problem().map(str::to_owned);
        self.problem.iter().cloned().chain(self.groups.iter().filter_map(title)).chain(wallpaper).collect()
    }
}

/// How the threads start and how long they wait for things to settle; tests bring their own desktop.
#[derive(Clone)]
pub(crate) struct Stage {
    /// Runs first on every thread that makes windows.
    pub enter: Arc<dyn Fn() + Send + Sync>,
    /// How long displays and Explorer get to settle after a change.
    pub settle: Duration,
    /// Opens an item, or for `true` the folder it is in.
    pub open: fn(&str, bool),
    /// Whether the lock, battery saver and the screen being off count.
    pub power: bool,
    #[cfg(test)]
    pub reads: Arc<std::sync::atomic::AtomicU32>,
}

impl Default for Stage {
    fn default() -> Self {
        Self {
            enter: Arc::new(|| {}),
            settle: Duration::from_secs(1),
            open: |path, folder| if folder { items::show_in_folder(path) } else { items::open(path) },
            power: true,
            #[cfg(test)]
            reads: Arc::default(),
        }
    }
}

struct State {
    settings: DesktopSettings,
    look: DesktopLook,
    wallpaper: (WallpaperStatus, bool),
    groups: Vec<GroupProblem>,
    problem: Option<String>,
    /// Changes the app has not been given yet.
    unsaved: bool,
    /// The thread that gives them to it.
    saver: Option<JoinHandle<()>>,
    saving: bool,
}

/// What the service and its threads share.
pub(crate) struct Shared {
    state: Mutex<State>,
    callbacks: DesktopCallbacks,
    pub stage: Stage,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub fn settings(&self) -> (DesktopSettings, DesktopLook) {
        let state = lock(&self.state);
        (state.settings.clone(), state.look)
    }

    pub fn readings(&self) -> Readings {
        (self.callbacks.readings)()
    }

    /// Takes something the person did on the desktop into the settings and hands them to the app, from a thread of its
    /// own: writing a file must not hold up the desktop.
    pub fn edit(self: &Arc<Self>, edit: Edit) {
        {
            let mut state = lock(&self.state);
            let before = state.settings.clone();
            edit.apply(&mut state.settings);
            if state.settings == before {
                return;
            }
            state.unsaved = true;
            if !state.saving {
                let shared = self.clone();
                let saver = std::thread::Builder::new().name("Desktop changes".to_owned()).spawn(move || shared.save());
                state.saving = saver.is_ok();
                state.saver = saver.ok();
            }
        }
        (self.callbacks.changed)();
    }

    fn save(&self) {
        loop {
            let settings = {
                let mut state = lock(&self.state);
                state.saving = std::mem::take(&mut state.unsaved);
                if !state.saving {
                    return;
                }
                state.settings.clone()
            };
            (self.callbacks.edited)(settings);
        }
    }

    fn update<T: PartialEq>(&self, part: impl FnOnce(&mut State) -> &mut T, value: T) {
        let new = {
            let mut state = lock(&self.state);
            let part = part(&mut state);
            let new = *part != value;
            *part = value;
            new
        };
        if new {
            (self.callbacks.changed)();
        }
    }

    pub fn set_wallpaper(&self, status: WallpaperStatus, paused: bool) {
        self.update(|state| &mut state.wallpaper, (status, paused));
    }

    pub fn set_groups(&self, problems: Vec<GroupProblem>) {
        self.update(|state| &mut state.groups, problems);
    }

    pub fn set_problem(&self, problem: Option<String>) {
        self.update(|state| &mut state.problem, problem);
    }
}

/// The threads. A new one waits for the one before it to end, so nothing here ever does.
#[derive(Default)]
struct Workers {
    desk: Option<Arc<desk::Post>>,
    desk_thread: Option<JoinHandle<()>>,
    wallpaper: Option<Arc<wallpaper::Post>>,
    wallpaper_thread: Option<JoinHandle<()>>,
}

/// Shows what the settings ask for on the desktop until it is dropped, which takes every window away and gives the
/// wallpaper back. Without groups, widgets and a wallpaper it does nothing at all.
pub struct DesktopService {
    shared: Arc<Shared>,
    workers: Mutex<Workers>,
}

impl DesktopService {
    /// Starts at once; windows appear a little later.
    pub fn start(settings: DesktopSettings, look: DesktopLook, callbacks: DesktopCallbacks) -> Self {
        Self::on_stage(settings, look, callbacks, Stage::default())
    }

    pub(crate) fn on_stage(settings: DesktopSettings, look: DesktopLook, callbacks: DesktopCallbacks, stage: Stage) -> Self {
        let state = State {
            settings,
            look,
            wallpaper: (WallpaperStatus::Off, false),
            groups: Vec::new(),
            problem: None,
            unsaved: false,
            saver: None,
            saving: false,
        };
        let service = Self { shared: Arc::new(Shared { state: Mutex::new(state), callbacks, stage }), workers: Mutex::default() };
        service.adjust();
        service
    }

    /// Changes to these settings. Returns at once.
    pub fn apply(&self, settings: DesktopSettings) {
        {
            let mut state = lock(&self.shared.state);
            if state.settings == settings {
                return;
            }
            state.settings = settings;
        }
        self.adjust();
        (self.shared.callbacks.changed)();
    }

    /// Changes the colours. Returns at once.
    pub fn set_look(&self, look: DesktopLook) {
        let new = std::mem::replace(&mut lock(&self.shared.state).look, look) != look;
        if let Some(desk) = lock(&self.workers).desk.as_ref().filter(|_| new) {
            desk.send(desk::Mail::Refresh);
        }
    }

    /// Looks again for folders and a video that could not be found or played.
    pub fn try_again(&self) {
        let workers = lock(&self.workers);
        if let Some(desk) = &workers.desk {
            desk.send(desk::Mail::TryAgain);
        }
        if let Some(wallpaper) = &workers.wallpaper {
            wallpaper.send(wallpaper::Mail::TryAgain);
        }
    }

    /// What is shown and what went wrong. Cheap.
    pub fn snapshot(&self) -> DesktopStatus {
        let state = lock(&self.shared.state);
        DesktopStatus {
            settings: state.settings.clone(),
            wallpaper: state.wallpaper.0,
            wallpaper_paused: state.wallpaper.1,
            groups: state.groups.clone(),
            problem: state.problem.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn on_desk(&self, work: impl FnOnce() + Send + 'static) {
        if let Some(desk) = &lock(&self.workers).desk {
            desk.send(desk::Mail::Run(Box::new(work)));
        }
    }

    /// Runs on both threads while their state is in use, as during a long drawing call.
    #[cfg(test)]
    pub(crate) fn while_busy(&self, work: impl Fn() + Clone + Send + 'static) {
        let same = work.clone();
        self.on_desk(move || {
            desk::with(|_| work());
        });
        if let Some(wallpaper) = &lock(&self.workers).wallpaper {
            wallpaper.send(wallpaper::Mail::Busy(Box::new(same)));
        }
    }

    /// How many items each group shows, in the order of the settings.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> Vec<usize> {
        let (send, receive) = std::sync::mpsc::channel();
        self.on_desk(move || {
            let _ = send.send(desk::with(|desk| desk.shown()).unwrap_or_default());
        });
        receive.recv_timeout(Duration::from_secs(20)).unwrap_or_default()
    }

    /// Whether no thread is running.
    #[cfg(test)]
    pub(crate) fn idle(&self) -> bool {
        let workers = lock(&self.workers);
        let over = |thread: &Option<JoinHandle<()>>| thread.as_ref().is_none_or(JoinHandle::is_finished);
        workers.desk.is_none() && workers.wallpaper.is_none() && over(&workers.desk_thread) && over(&workers.wallpaper_thread)
    }

    /// Starts, tells or ends the threads as the settings need.
    fn adjust(&self) {
        let mut workers = lock(&self.workers);
        let settings = self.shared.settings().0;
        match (&workers.desk, settings.has_surfaces()) {
            (Some(desk), true) => desk.send(desk::Mail::Refresh),
            (Some(desk), false) => {
                desk.send(desk::Mail::Quit);
                workers.desk = None;
            }
            (None, true) => {
                let (post, thread) = desk::spawn(self.shared.clone(), workers.desk_thread.take());
                (workers.desk, workers.desk_thread) = (Some(post), thread);
            }
            (None, false) => {}
        }
        match (&workers.wallpaper, &settings.wallpaper.0) {
            (Some(wallpaper), Some(video)) => wallpaper.send(wallpaper::Mail::Show(video.clone())),
            (Some(wallpaper), None) => {
                wallpaper.send(wallpaper::Mail::Quit);
                workers.wallpaper = None;
            }
            (None, Some(video)) => {
                let (post, thread) = wallpaper::spawn(self.shared.clone(), video.clone(), workers.wallpaper_thread.take());
                (workers.wallpaper, workers.wallpaper_thread) = (Some(post), thread);
            }
            (None, None) => {}
        }
    }
}

impl Drop for DesktopService {
    fn drop(&mut self) {
        let mut workers = std::mem::take(&mut *lock(&self.workers));
        if let Some(desk) = workers.desk.take() {
            desk.send(desk::Mail::Quit);
        }
        if let Some(wallpaper) = workers.wallpaper.take() {
            wallpaper.send(wallpaper::Mail::Quit);
        }
        for thread in [workers.desk_thread.take(), workers.wallpaper_thread.take()].into_iter().flatten() {
            let _ = thread.join();
        }
        // Whatever was changed last still reaches the app.
        let saver = lock(&self.shared.state).saver.take();
        if let Some(saver) = saver {
            let _ = saver.join();
        }
    }
}

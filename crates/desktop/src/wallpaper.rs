//! The thread that shows a video between the wallpaper and the desktop icons.
//!
//! It is there only while a video is chosen. The video stands still, and nothing here runs, while nobody can see it or
//! power is short.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WAIT_FAILED, WPARAM};
use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RedrawWindow, ScreenToClient};
use windows::Win32::Media::MediaFoundation::{
    MF_MEDIA_ENGINE_EVENT, MF_MEDIA_ENGINE_EVENT_CANPLAY, MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
};
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
    WTSSessionInfoEx, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::SystemServices::{GUID_CONSOLE_DISPLAY_STATE, GUID_POWER_SAVING_STATUS};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateWaitableTimerExW, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND, GWLP_USERDATA, GetWindowLongPtrW, HTTRANSPARENT,
    KillTimer, LWA_ALPHA, MSG, MSGFLT_ALLOW, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PBT_APMRESUMEAUTOMATIC,
    PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SW_SHOWNA,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_LONG_PTR_INDEX, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_DESTROY, WM_DEVICECHANGE,
    WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_NCHITTEST, WM_POWERBROADCAST, WM_QUIT, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_CHILD,
    WS_DISABLED, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::{GUID, PCWSTR, w};

use crate::desk::instance;
use crate::player::{self, Canvas, Media, Player, Refused};
use crate::screen::{self, Layer};
use crate::service::{Shared, lock};

const WAKE: u32 = WM_APP + 1;
/// What the engine says: an event, and which video it is about.
const ENGINE: u32 = WM_APP + 2;
const TIMER: usize = 1;

/// How long to wait for the desktop window, and how often.
const RETRY: Duration = Duration::from_secs(2);
const TRIES: u32 = 10;
/// Windows get to finish moving before they are looked at.
const PAUSE_SETTLE: Duration = Duration::from_millis(300);
/// How often windows are looked at besides, for what Windows doesn't announce, such as a click on Maximize.
const LOOK: Duration = Duration::from_secs(1);
/// A file that has shown nothing by then won't.
const GIVE_UP: Duration = Duration::from_secs(30);

/// How the video wallpaper is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WallpaperStatus {
    #[default]
    Off,
    Starting,
    Playing,
    FileMissing,
    CannotPlay,
    NoDesktop,
}

impl WallpaperStatus {
    /// For a notice.
    pub fn problem(self) -> Option<&'static str> {
        match self {
            Self::Off | Self::Starting | Self::Playing => None,
            Self::FileMissing => Some("The wallpaper video was not found."),
            Self::CannotPlay => Some("That video can't be played. Try an MP4 file."),
            Self::NoDesktop => Some("The desktop was not found, so the video isn't shown."),
        }
    }

    /// The line under "Video wallpaper" on the page.
    pub fn note(self, video: Option<&str>) -> String {
        let Some(video) = video else { return "Off".to_owned() };
        let name = video.rsplit(['\\', '/']).next().filter(|name| !name.is_empty()).unwrap_or(video);
        let more = match self {
            Self::Off | Self::Starting => return name.to_owned(),
            Self::Playing => "muted, paused while a window is maximized",
            Self::FileMissing => "file not found",
            Self::CannotPlay => "this video can't be played",
            Self::NoDesktop => "the desktop wasn't found",
        };
        format!("{name} · {more}")
    }
}

pub(crate) enum Mail {
    Show(String),
    TryAgain,
    Quit,
    /// Runs while the state is in use.
    #[cfg(test)]
    Busy(Box<dyn FnOnce() + Send>),
}

#[derive(Default)]
pub(crate) struct Post {
    mail: Mutex<Vec<Mail>>,
    window: AtomicIsize,
}

impl Post {
    pub fn send(&self, mail: Mail) {
        lock(&self.mail).push(mail);
        let window = self.window.load(Ordering::SeqCst);
        if window != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut _)), WAKE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// Starts the thread, which first waits for the one `before` it to take its windows away.
pub(crate) fn spawn(shared: Arc<Shared>, video: String, before: Option<JoinHandle<()>>) -> (Arc<Post>, Option<JoinHandle<()>>) {
    let post = Arc::new(Post::default());
    post.send(Mail::Show(video));
    let (own, for_problem) = (post.clone(), shared.clone());
    let thread = std::thread::Builder::new().name("Video wallpaper".to_owned()).spawn(move || {
        if let Some(before) = before {
            let _ = before.join();
        }
        run(&shared, &own);
        shared.set_wallpaper(WallpaperStatus::Off, false);
    });
    if thread.is_err() {
        for_problem.set_wallpaper(WallpaperStatus::CannotPlay, false);
    }
    (post, thread.ok())
}

fn run(shared: &Arc<Shared>, post: &Arc<Post>) {
    (shared.stage.enter)();
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let media = Media::new();
    let Some(wall) = Wall::new(shared.clone(), post.clone(), media.is_some()) else {
        shared.set_wallpaper(WallpaperStatus::CannotPlay, false);
        wait_for_quit(post);
        return;
    };
    WALL.set(Some(wall));
    act(Wall::open_mail);
    pump();
    post.window.store(0, Ordering::SeqCst);
    let wall = WALL.take();
    drop(wall);
    drop(media);
}

/// Without a window nothing can be shown; the thread stays until it is no longer wanted, so what went wrong does too.
fn wait_for_quit(post: &Post) {
    while !lock(&post.mail).iter().any(|mail| matches!(mail, Mail::Quit)) {
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn pump() {
    let mut message = MSG::default();
    let Some(clock) = with(|wall| wall.clock.0) else { return };
    loop {
        let woken = unsafe { MsgWaitForMultipleObjectsEx(Some(&[clock]), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if woken.0 == 0 {
            act(Wall::next_picture);
        } else if woken == WAIT_FAILED {
            std::thread::sleep(Duration::from_millis(100));
        }
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                return;
            }
            unsafe { DispatchMessageW(&message) };
        }
    }
}

thread_local! {
    static WALL: RefCell<Option<Wall>> = const { RefCell::new(None) };
    /// What Windows said while the state was in use: drawing and moving windows let messages from other programs in.
    static MISSED: RefCell<VecDeque<Work>> = const { RefCell::new(VecDeque::new()) };
}

type Work = Box<dyn FnOnce(&mut Wall)>;

fn with<T>(work: impl FnOnce(&mut Wall) -> T) -> Option<T> {
    WALL.try_with(|wall| wall.try_borrow_mut().ok()?.as_mut().map(work)).ok()?
}

/// Changes something, at once or as soon as the state is free.
fn act(work: impl FnOnce(&mut Wall) + 'static) {
    let mut next: Option<Work> = Some(Box::new(work));
    if WALL.try_with(|wall| wall.try_borrow_mut().is_err()).unwrap_or(false) {
        return MISSED.with(|missed| missed.borrow_mut().extend(next));
    }
    while let Some(work) = next {
        with(|wall| {
            work(wall);
            wall.arm();
        });
        next = MISSED.with(|missed| missed.borrow_mut().pop_front());
    }
}

/// Rings when the next picture is due.
struct Clock(HANDLE);

impl Clock {
    fn new() -> Option<Self> {
        // Windows before 1803 only has the coarse kind.
        let make = |flags| unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), flags, TIMER_ALL_ACCESS.0) };
        make(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION).or_else(|_| make(0)).ok().map(Self)
    }

    fn set(&self, wait: Duration) {
        // Negative: from now, in steps of 100 ns.
        let due = -(wait.as_nanos() as i64 / 100).max(1);
        let _ = unsafe { SetWaitableTimer(self.0, &due, 0, None, None, false) };
    }

    fn stop(&self) {
        let _ = unsafe { CancelWaitableTimer(self.0) };
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Why the video stands still.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reasons {
    /// A window is maximized, or an app fills a display.
    covered: bool,
    battery_saver: bool,
    locked: bool,
    display_off: bool,
}

impl Reasons {
    fn any(self) -> bool {
        self.covered || self.unseen()
    }

    /// Reasons Windows tells about, so there is no need to look at the windows meanwhile.
    fn unseen(self) -> bool {
        self.battery_saver || self.locked || self.display_off
    }
}

/// The video on one display.
struct Screen {
    window: HWND,
    canvas: Canvas,
}

impl Screen {
    fn close(self) {
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            drop(self.canvas);
            let _ = DestroyWindow(self.window);
        }
    }
}

struct Wall {
    shared: Arc<Shared>,
    post: Arc<Post>,
    events: HWND,
    media: bool,
    clock: Clock,
    video: String,
    status: WallpaperStatus,
    player: Option<Player>,
    /// Tells what one video's engine says from what the one before it said.
    session: isize,
    interval: Duration,
    ready: bool,
    playing: bool,
    screens: Vec<Screen>,
    layer: Option<Layer>,
    reasons: Reasons,
    hooks: Vec<HWINEVENTHOOK>,
    power: Vec<HPOWERNOTIFY>,
    /// Tries to find the desktop window.
    place: Option<Instant>,
    tries: u32,
    look: Option<Instant>,
    give_up: Option<Instant>,
    /// Try the file again: its disk may be back.
    reopen: Option<Instant>,
    /// Pictures that could not be shown in a row.
    failures: u32,
    armed: Option<Instant>,
}

const VIDEO: PCWSTR = w!("Soltex.Desktop.Video");
const EVENTS: PCWSTR = w!("Soltex.Desktop.VideoEvents");

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let class = |name: PCWSTR, procedure| WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: procedure,
            hInstance: instance(),
            lpszClassName: name,
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&class(VIDEO, Some(video_procedure)));
            RegisterClassExW(&class(EVENTS, Some(events_procedure)));
        }
    });
}

impl Wall {
    fn new(shared: Arc<Shared>, post: Arc<Post>, media: bool) -> Option<Self> {
        register();
        let clock = Clock::new()?;
        let events =
            unsafe { CreateWindowExW(WS_EX_TOOLWINDOW, EVENTS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance()), None).ok()? };
        let watched = shared.stage.power;
        let power = unsafe {
            SetWindowLongPtrW(events, GWLP_USERDATA, 1);
            let _ = windows::Win32::UI::WindowsAndMessaging::ChangeWindowMessageFilterEx(
                events,
                screen::explorer_started(),
                MSGFLT_ALLOW,
                None,
            );
            if watched {
                let _ = WTSRegisterSessionNotification(events, NOTIFY_FOR_THIS_SESSION);
            }
            // Windows answers each with how it is now.
            let ask = |setting: &GUID| RegisterPowerSettingNotification(HANDLE(events.0), setting, DEVICE_NOTIFY_WINDOW_HANDLE).ok();
            [&GUID_POWER_SAVING_STATUS, &GUID_CONSOLE_DISPLAY_STATE].into_iter().filter(|_| watched).filter_map(ask).collect()
        };
        post.window.store(events.0 as isize, Ordering::SeqCst);
        Some(Self {
            shared,
            post,
            events,
            media,
            clock,
            video: String::new(),
            status: WallpaperStatus::Off,
            player: None,
            session: 0,
            interval: Duration::from_millis(33),
            ready: false,
            playing: false,
            screens: Vec::new(),
            layer: None,
            reasons: Reasons { locked: watched && locked(), ..Default::default() },
            hooks: Vec::new(),
            power,
            place: None,
            tries: 0,
            look: None,
            give_up: None,
            reopen: None,
            failures: 0,
            armed: None,
        })
    }

    fn open_mail(&mut self) {
        let mails = std::mem::take(&mut *lock(&self.post.mail));
        for mail in mails {
            match mail {
                Mail::Show(video) if video == self.video => {}
                Mail::Show(video) => {
                    self.video = video;
                    self.open();
                }
                Mail::TryAgain if self.status.problem().is_some() => self.open(),
                Mail::TryAgain => {}
                Mail::Quit => unsafe { PostQuitMessage(0) },
                #[cfg(test)]
                Mail::Busy(work) => work(),
            }
        }
    }

    fn tell(&mut self, status: WallpaperStatus) {
        self.status = status;
        let paused = status == WallpaperStatus::Playing && self.reasons.any();
        self.shared.set_wallpaper(status, paused);
    }

    /// Stops the video there is and opens the chosen one. Its windows come with its first picture.
    fn open(&mut self) {
        self.close();
        self.tell(WallpaperStatus::Starting);
        self.session += 1;
        let opened = if self.media { Player::open(&self.video, self.events, ENGINE, self.session) } else { Err(Refused::Unplayable) };
        match opened {
            Ok(player) => {
                self.player = Some(player);
                self.give_up = Some(Instant::now() + GIVE_UP);
            }
            Err(Refused::Missing) => self.tell(WallpaperStatus::FileMissing),
            Err(Refused::Unplayable) => self.tell(WallpaperStatus::CannotPlay),
        }
    }

    fn close(&mut self) {
        self.take_down();
        self.player = None;
        (self.ready, self.playing, self.failures) = (false, false, 0);
        (self.place, self.look, self.give_up, self.reopen) = (None, None, None, None);
        self.clock.stop();
    }

    fn fail(&mut self) {
        self.close();
        self.tell(WallpaperStatus::CannotPlay);
    }

    /// Takes the video off the screens and lets Explorer draw its wallpaper again.
    fn take_down(&mut self) {
        self.screens.drain(..).for_each(Screen::close);
        if let Some(layer) = self.layer.take() {
            unsafe {
                let _ = RedrawWindow(Some(layer.parent), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
            }
        }
        for hook in self.hooks.drain(..) {
            let _ = unsafe { UnhookWinEvent(hook) };
        }
    }

    fn said(&mut self, event: MF_MEDIA_ENGINE_EVENT, session: isize) {
        let Some(player) = self.player.as_ref().filter(|_| session == self.session) else { return };
        if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA {
            if player.prepare() {
                self.interval = player.interval();
            } else {
                // Only sound. The desktop stays as it was.
                self.fail();
            }
        } else if event == MF_MEDIA_ENGINE_EVENT_CANPLAY && !self.ready {
            self.ready = true;
            self.run_or_rest();
        } else if event == MF_MEDIA_ENGINE_EVENT_ERROR {
            self.fail();
        }
    }

    /// Plays while someone can see it. The very first picture is always played for, so there is one to stand still on.
    fn run_or_rest(&mut self) {
        let Some(player) = self.player.as_ref().filter(|_| self.ready) else { return };
        let waiting = self.screens.is_empty() && self.place.is_some();
        let play = !waiting && self.status != WallpaperStatus::NoDesktop && (self.screens.is_empty() || !self.reasons.any());
        if play != self.playing {
            self.playing = play;
            if play {
                player.play();
                self.clock.set(Duration::from_millis(1));
            } else {
                player.pause();
                self.clock.stop();
            }
        }
        self.look = (!self.screens.is_empty() && !self.reasons.unseen()).then(|| self.look.unwrap_or(Instant::now() + LOOK));
    }

    /// The clock rang: shows a new picture if there is one.
    fn next_picture(&mut self) {
        let Some(player) = self.player.as_ref().filter(|_| self.playing) else { return };
        let Some((time, now)) = player.tick() else {
            self.clock.set((self.interval / 4).max(Duration::from_millis(4)));
            return;
        };
        let wait = player::wait(self.interval, time, now);
        if self.screens.is_empty() {
            self.clock.set(wait);
            self.tries = 0;
            self.put_up();
            return;
        }
        let shown = self.screens.iter().try_for_each(|screen| player.draw(&screen.canvas));
        self.clock.set(wait);
        match shown {
            Ok(()) => self.failures = 0,
            Err(_) => {
                self.failures += 1;
                // A driver update or another graphics card: starts over, and gives up when that doesn't help.
                if self.failures == 30 {
                    self.open();
                    self.failures = 31;
                } else if self.failures > 90 {
                    self.fail();
                }
            }
        }
    }

    /// Puts the current picture on every display, or waits for the desktop window.
    fn put_up(&mut self) {
        self.place = None;
        let Some(layer) = screen::wallpaper_layer() else {
            self.tries += 1;
            if self.tries > TRIES {
                self.give_up = None;
                self.tell(WallpaperStatus::NoDesktop);
            } else {
                self.place = Some(Instant::now() + RETRY.min(self.shared.stage.settle * 2));
            }
            self.run_or_rest();
            return;
        };
        let Some((width, height, shape)) = self.player.as_ref().and_then(Player::size) else { return self.fail() };
        self.layer = Some(layer);
        for display in screen::displays() {
            let size = (display.bounds.width(), display.bounds.height());
            let view = player::view(shape, size);
            let (across, down) = player::surface_size((width, height), &view, size);
            let Some(window) = self.window(&layer, &display.bounds) else { continue };
            let canvas = self.player.as_ref().and_then(|player| {
                let canvas = player.canvas(window, across, down, view).ok()?;
                // Drawn before it is shown, so the wallpaper goes over into the video without a black moment.
                player.draw(&canvas).ok()?;
                Some(canvas)
            });
            let Some(canvas) = canvas else {
                unsafe {
                    SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(window);
                }
                continue;
            };
            unsafe {
                let _ = ShowWindow(window, SW_SHOWNA);
            }
            self.screens.push(Screen { window, canvas });
        }
        if self.screens.is_empty() {
            return self.fail();
        }
        self.give_up = None;
        self.watch();
        self.reasons.covered = !self.reasons.unseen() && screen::covered();
        self.tell(WallpaperStatus::Playing);
        self.run_or_rest();
    }

    fn window(&self, layer: &Layer, bounds: &crate::layout::Pixels) -> Option<HWND> {
        let mut corner = POINT { x: bounds.left, y: bounds.top };
        unsafe {
            let _ = ScreenToClient(layer.parent, &mut corner);
            let make = |more| {
                CreateWindowExW(
                    WS_EX_NOPARENTNOTIFY | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | more,
                    VIDEO,
                    w!(""),
                    WS_CHILD | WS_DISABLED,
                    corner.x,
                    corner.y,
                    bounds.width(),
                    bounds.height(),
                    Some(layer.parent),
                    None,
                    Some(instance()),
                    None,
                )
            };
            // Layered lets clicks through to another program's window. Only programs whose manifest names Windows 10 may.
            let window = make(WS_EX_LAYERED).or_else(|_| make(WINDOW_EX_STYLE(0))).ok()?;
            SetWindowLongPtrW(window, GWLP_USERDATA, 1);
            let _ = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA);
            if let Some(icons) = layer.below {
                let _ = SetWindowPos(window, Some(icons), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            Some(window)
        }
    }

    /// Hears about other windows while there is a video to pause.
    fn watch(&mut self) {
        if !self.hooks.is_empty() {
            return;
        }
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        for (from, to) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ] {
            let hook = unsafe { SetWinEventHook(from, to, None, Some(window_event), 0, 0, flags) };
            if !hook.is_invalid() {
                self.hooks.push(hook);
            }
        }
    }

    fn windows_changed(&mut self) {
        let soon = Instant::now() + PAUSE_SETTLE;
        self.look = self.look.map(|look| look.min(soon));
    }

    fn because(&mut self, change: impl FnOnce(&mut Reasons)) {
        let before = self.reasons;
        change(&mut self.reasons);
        if self.reasons == before {
            return;
        }
        if before.unseen() && !self.reasons.unseen() && !self.screens.is_empty() {
            self.reasons.covered = screen::covered();
        }
        self.tell(self.status);
        self.run_or_rest();
    }

    fn arm(&mut self) {
        let next = [self.place, self.look, self.give_up, self.reopen].into_iter().flatten().min();
        if next == self.armed {
            return;
        }
        self.armed = next;
        unsafe {
            match next {
                Some(next) => {
                    let wait = next.saturating_duration_since(Instant::now()).as_millis().clamp(1, 60_000_000) as u32 + 1;
                    SetTimer(Some(self.events), TIMER, wait, None);
                }
                None => {
                    let _ = KillTimer(Some(self.events), TIMER);
                }
            }
        }
    }

    fn tick(&mut self) {
        self.armed = None;
        let now = Instant::now();
        let due = |deadline: &mut Option<Instant>| deadline.take_if(|deadline| *deadline <= now).is_some();
        if due(&mut self.give_up) {
            return self.fail();
        }
        if due(&mut self.reopen) && self.status == WallpaperStatus::FileMissing {
            return self.open();
        }
        if due(&mut self.place) {
            self.put_up();
        }
        if due(&mut self.look) {
            self.look = Some(now + LOOK);
            let covered = screen::covered();
            self.because(|reasons| reasons.covered = covered);
        }
    }

    /// Displays changed or Explorer started: makes the windows anew once that is over.
    fn place_again(&mut self) {
        if self.player.is_none() || !self.ready {
            return;
        }
        if self.status == WallpaperStatus::NoDesktop {
            self.tell(WallpaperStatus::Starting);
        }
        self.tries = 0;
        self.place = Some(Instant::now() + self.shared.stage.settle);
    }

    /// Explorer took a window with it as it ended.
    fn lost(&mut self, window: HWND) {
        if self.screens.iter().any(|screen| screen.window == window) {
            self.layer = None;
            self.take_down();
            self.place_again();
            self.run_or_rest();
        }
    }

    fn power(&mut self, setting: GUID, value: u8) {
        if setting == GUID_POWER_SAVING_STATUS {
            self.because(|reasons| reasons.battery_saver = value != 0);
        } else if setting == GUID_CONSOLE_DISPLAY_STATE {
            self.because(|reasons| reasons.display_off = value == 0);
        }
    }

    fn news(&mut self, message: u32, wparam: WPARAM) {
        match message {
            WM_DISPLAYCHANGE => self.place_again(),
            WM_DEVICECHANGE if self.status == WallpaperStatus::FileMissing => {
                self.reopen = Some(Instant::now() + self.shared.stage.settle);
            }
            WM_WTSSESSION_CHANGE => match wparam.0 {
                // Someone else's session is on the screen, or the lock screen.
                2 | 7 => self.because(|reasons| reasons.locked = true),
                1 | 8 => self.because(|reasons| reasons.locked = false),
                _ => {}
            },
            WM_POWERBROADCAST if wparam.0 as u32 == PBT_APMRESUMEAUTOMATIC => self.windows_changed(),
            _ if message == screen::explorer_started() => self.place_again(),
            _ => {}
        }
    }
}

impl Drop for Wall {
    fn drop(&mut self) {
        self.close();
        for notification in self.power.drain(..) {
            let _ = unsafe { UnregisterPowerSettingNotification(notification) };
        }
        unsafe {
            let _ = KillTimer(Some(self.events), TIMER);
            let _ = WTSUnRegisterSessionNotification(self.events);
            SetWindowLongPtrW(self.events, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.events);
        }
    }
}

/// Whether the PC is locked right now.
fn locked() -> bool {
    unsafe {
        let (mut buffer, mut bytes) = (windows::core::PWSTR::null(), 0);
        if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes).is_err() || buffer.is_null() {
            return false;
        }
        let locked = bytes as usize >= size_of::<WTSINFOEXW>() && {
            let info = buffer.0.cast::<WTSINFOEXW>().read_unaligned();
            // 0 is locked, 1 is not, and anything else is not known.
            info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == 0
        };
        WTSFreeMemory(buffer.0.cast());
        locked
    }
}

unsafe extern "system" fn window_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let _ = catch_unwind(|| act(Wall::windows_changed));
}

const ID: WINDOW_LONG_PTR_INDEX = GWLP_USERDATA;

unsafe extern "system" fn video_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        // Every click is for the desktop.
        WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_DESTROY if unsafe { GetWindowLongPtrW(window, ID) } != 0 => {
            let _ = catch_unwind(|| act(move |wall| wall.lost(window)));
        }
        _ => {}
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe extern "system" fn events_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        if unsafe { GetWindowLongPtrW(window, ID) } == 0 {
            return None;
        }
        match message {
            WAKE => act(Wall::open_mail),
            ENGINE => act(move |wall| wall.said(MF_MEDIA_ENGINE_EVENT(wparam.0 as i32), lparam.0)),
            WM_TIMER if wparam.0 == TIMER => act(Wall::tick),
            WM_POWERBROADCAST => {
                if wparam.0 as u32 == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                    // SAFETY: Windows passes a POWERBROADCAST_SETTING with this message; both settings are a number.
                    let setting = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
                    let (setting, value) = (setting.PowerSetting, setting.Data[0]);
                    act(move |wall| wall.power(setting, value));
                } else {
                    act(move |wall| wall.news(message, wparam));
                }
                return Some(LRESULT(1));
            }
            WM_DISPLAYCHANGE | WM_DEVICECHANGE | WM_WTSSESSION_CHANGE => act(move |wall| wall.news(message, wparam)),
            _ if message == screen::explorer_started() => act(move |wall| wall.news(message, wparam)),
            _ => return None,
        }
        Some(LRESULT(0))
    }));
    handled.ok().flatten().unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_says_how_the_video_is_doing() {
        let video = Some(r"C:\Videos\Rain.mp4");
        assert_eq!(WallpaperStatus::Off.note(None), "Off");
        for (status, note, problem) in [
            (WallpaperStatus::Starting, "Rain.mp4", false),
            (WallpaperStatus::Playing, "Rain.mp4 · muted, paused while a window is maximized", false),
            (WallpaperStatus::FileMissing, "Rain.mp4 · file not found", true),
            (WallpaperStatus::CannotPlay, "Rain.mp4 · this video can't be played", true),
            (WallpaperStatus::NoDesktop, "Rain.mp4 · the desktop wasn't found", true),
        ] {
            assert_eq!((status.note(video).as_str(), status.problem().is_some()), (note, problem));
        }
    }

    #[test]
    fn any_reason_pauses_and_some_need_no_looking() {
        assert!(!Reasons::default().any());
        let covered = Reasons { covered: true, ..Default::default() };
        assert!(covered.any() && !covered.unseen());
        for unseen in [
            Reasons { battery_saver: true, ..Default::default() },
            Reasons { locked: true, ..Default::default() },
            Reasons { display_off: true, ..Default::default() },
        ] {
            assert!(unseen.any() && unseen.unseen());
        }
    }
}

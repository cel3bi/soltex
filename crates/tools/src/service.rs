//! The everyday tools that work outside the app's window: shortcuts, window zones, key remapping and keep awake.
//!
//! One thread owns the shortcuts, the zones and keep awake; key remapping and picking from the screen have their own. Each
//! hook and window exists only while something needs it, and all of them go when [`ToolsService`] is dropped.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, EXECUTION_STATE, SetThreadExecutionState};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GetForegroundWindow, GetMessageW, KillTimer, MSG, PM_NOREMOVE,
    PeekMessageW, PostThreadMessageW, SetTimer, WINEVENT_OUTOFCONTEXT, WM_APP, WM_HOTKEY, WM_QUIT, WM_TIMER,
};

use crate::overlay::Overlay;
use crate::picker::{Kind, Picked, Picker};
use crate::picker_view::hex;
use crate::remap::KeyHook;
use crate::settings::{KeyRemaps, ToolsSettings, WindowZonesLayout};
use crate::zones::{self, Drag};
use crate::{clipboard, lock, ocr, pin, screen};

/// How the service tells the app something. Both run on the service's threads and must return quickly.
#[derive(Clone)]
pub struct ToolsCallbacks {
    /// [`ToolsService::snapshot`] has something new.
    pub changed: Arc<dyn Fn() + Send + Sync>,
    /// Something to tell the person now, such as "#F76F53 copied": they may be in another app.
    pub message: Arc<dyn Fn(&str) + Send + Sync>,
}

/// Why a tool that is turned on doesn't work, in words for the person. `None`: it works, or it is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolsSnapshot {
    pub always_on_top: Option<&'static str>,
    pub color_picker: Option<&'static str>,
    pub text_extractor: Option<&'static str>,
    pub zones: Option<&'static str>,
    pub remaps: Option<&'static str>,
    pub keep_awake: Option<&'static str>,
    /// Windows keeps the PC and its screens on.
    pub awake: bool,
}

const TAKEN: &str = "This shortcut is already used by another app.";
const NO_ZONES: &str = "Windows did not let Soltex follow dragged windows.";
const NO_REMAPS: &str = "Windows did not let Soltex remap keys.";
const NO_AWAKE: &str = "Windows did not accept this.";
const NOT_RUNNING: &str = "The tools could not start.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortcut {
    AlwaysOnTop,
    ColorPicker,
    TextExtractor,
}

impl Shortcut {
    const ALL: [Self; 3] = [Self::AlwaysOnTop, Self::ColorPicker, Self::TextExtractor];

    fn id(self) -> i32 {
        match self {
            Self::AlwaysOnTop => 0x5101,
            Self::ColorPicker => 0x5102,
            Self::TextExtractor => 0x5103,
        }
    }
}

/// What the app wants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Wanted {
    settings: ToolsSettings,
    awake: bool,
}

/// The parts of Windows the tools switch on and off. Each answers whether it worked; turning off always does.
trait Host {
    fn shortcut(&mut self, shortcut: Shortcut, on: bool) -> bool;
    fn zones(&mut self, on: bool) -> bool;
    fn remaps(&mut self, remaps: &KeyRemaps) -> bool;
    fn awake(&mut self, on: bool) -> bool;
}

/// What is switched on now.
#[derive(Default)]
struct Switches {
    shortcuts: [bool; 3],
    zones: bool,
    remaps: KeyRemaps,
    awake: bool,
}

impl Switches {
    /// Changes only what is different, and tries again what failed before.
    fn apply(&mut self, wanted: &Wanted, host: &mut dyn Host) -> ToolsSnapshot {
        let settings = &wanted.settings;
        let mut problems = [None; 3];
        let on = [settings.always_on_top, settings.color_picker, settings.text_extractor];
        for (index, shortcut) in Shortcut::ALL.into_iter().enumerate() {
            if self.shortcuts[index] != on[index] {
                self.shortcuts[index] = host.shortcut(shortcut, on[index]) && on[index];
            }
            problems[index] = (on[index] && !self.shortcuts[index]).then_some(TAKEN);
        }
        let zones = settings.zones != WindowZonesLayout::Off;
        if self.zones != zones {
            self.zones = host.zones(zones) && zones;
        }
        let mut remaps = None;
        if self.remaps != settings.remaps {
            if host.remaps(&settings.remaps) {
                self.remaps = settings.remaps.clone();
            } else {
                // The hook is gone now, so what it did before must be asked for again too.
                self.remaps = KeyRemaps::default();
                remaps = Some(NO_REMAPS);
            }
        }
        if self.awake != wanted.awake {
            self.awake = host.awake(wanted.awake) && wanted.awake;
        }
        let [always_on_top, color_picker, text_extractor] = problems;
        ToolsSnapshot {
            always_on_top,
            color_picker,
            text_extractor,
            zones: (zones && !self.zones).then_some(NO_ZONES),
            remaps,
            keep_awake: (wanted.awake && !self.awake).then_some(NO_AWAKE),
            awake: self.awake,
        }
    }
}

struct Shared {
    wanted: Mutex<Wanted>,
    accent: Mutex<u32>,
    snapshot: Mutex<ToolsSnapshot>,
    callbacks: ToolsCallbacks,
}

impl Shared {
    fn publish(&self, snapshot: ToolsSnapshot) {
        if std::mem::replace(&mut *lock(&self.snapshot), snapshot) != snapshot {
            (self.callbacks.changed)();
        }
    }
}

/// Messages to the service's thread.
const APPLY: u32 = WM_APP;
const PICK_COLOR: u32 = WM_APP + 1;
const EXTRACT_TEXT: u32 = WM_APP + 2;
/// A window began or stopped being moved; the window is in the message.
const MOVE_BEGAN: u32 = WM_APP + 3;
const MOVE_ENDED: u32 = WM_APP + 4;
/// How often the pointer is looked at while a window is dragged.
const TRACK_EVERY: u32 = 33;

/// The tools that work outside the app's window. Every method returns at once. Dropping it turns everything off, and waits
/// for text that is being read at that moment.
pub struct ToolsService {
    shared: Arc<Shared>,
    thread: u32,
    join: Option<JoinHandle<()>>,
}

impl ToolsService {
    /// Starts what the settings turn on. `accent` is `0xRRGGBB`.
    pub fn start(settings: ToolsSettings, accent: u32, callbacks: ToolsCallbacks) -> Self {
        let shared = Arc::new(Shared {
            wanted: Mutex::new(Wanted { settings, awake: false }),
            accent: Mutex::new(accent),
            snapshot: Mutex::default(),
            callbacks,
        });
        let theirs = shared.clone();
        let (ready, started) = mpsc::channel();
        let join = std::thread::Builder::new().name("Tools".into()).spawn(move || run(theirs, &ready)).ok();
        let thread = started.recv().unwrap_or(0);
        if thread == 0 {
            lock(&shared.snapshot).always_on_top = Some(NOT_RUNNING);
        }
        Self { shared, thread, join }
    }

    /// Takes over changed settings. Calling it with the same ones tries again what didn't work, such as a shortcut another
    /// app had.
    pub fn apply(&self, settings: ToolsSettings) {
        lock(&self.shared.wanted).settings = settings;
        self.post(APPLY);
    }

    pub fn set_accent(&self, accent: u32) {
        *lock(&self.shared.accent) = accent;
    }

    /// Keeps the PC and its screens on until this is turned off or the service ends. Never saved: a laptop that doesn't
    /// sleep should be a choice for today.
    pub fn set_keep_awake(&self, on: bool) {
        lock(&self.shared.wanted).awake = on;
        self.post(APPLY);
    }

    /// Lets the person pick a color, as its shortcut does.
    pub fn pick_color(&self) {
        self.post(PICK_COLOR);
    }

    /// Lets the person drag over text to copy it, as its shortcut does.
    pub fn extract_text(&self) {
        self.post(EXTRACT_TEXT);
    }

    pub fn snapshot(&self) -> ToolsSnapshot {
        *lock(&self.shared.snapshot)
    }

    fn post(&self, message: u32) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for ToolsService {
    fn drop(&mut self) {
        self.post(WM_QUIT);
        if let Some(thread) = self.join.take() {
            let _ = thread.join();
        }
    }
}

/// The real Windows. Everything belongs to the thread that made it.
#[derive(Default)]
struct WindowsHost {
    events: Option<HWINEVENTHOOK>,
    keys: Option<KeyHook>,
}

impl Host for WindowsHost {
    fn shortcut(&mut self, shortcut: Shortcut, on: bool) -> bool {
        let (keys, letter) = match shortcut {
            Shortcut::AlwaysOnTop => (MOD_WIN | MOD_CONTROL, b'T'),
            Shortcut::ColorPicker => (MOD_WIN | MOD_SHIFT, b'C'),
            Shortcut::TextExtractor => (MOD_WIN | MOD_SHIFT, b'T'),
        };
        unsafe {
            if on {
                RegisterHotKey(None, shortcut.id(), keys | MOD_NOREPEAT, letter.into()).is_ok()
            } else {
                UnregisterHotKey(None, shortcut.id()).is_ok()
            }
        }
    }

    fn zones(&mut self, on: bool) -> bool {
        unsafe {
            if let Some(events) = self.events.take() {
                let _ = UnhookWinEvent(events);
            }
            if on {
                let (first, last) = (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND);
                let events = SetWinEventHook(first, last, None, Some(on_move), 0, 0, WINEVENT_OUTOFCONTEXT);
                self.events = (!events.is_invalid()).then_some(events);
            }
        }
        self.events.is_some() == on
    }

    fn remaps(&mut self, remaps: &KeyRemaps) -> bool {
        KeyHook::apply(&mut self.keys, remaps)
    }

    fn awake(&mut self, on: bool) -> bool {
        let state = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
        unsafe { SetThreadExecutionState(state) != EXECUTION_STATE(0) }
    }
}

/// Runs while this thread reads its messages, so it only notes what happened.
unsafe extern "system" fn on_move(_hook: HWINEVENTHOOK, event: u32, window: HWND, object: i32, _child: i32, _thread: u32, _time: u32) {
    if object == 0 && !window.is_invalid() {
        let message = if event == EVENT_SYSTEM_MOVESIZESTART { MOVE_BEGAN } else { MOVE_ENDED };
        unsafe {
            let _ = PostThreadMessageW(GetCurrentThreadId(), message, WPARAM(window.0 as usize), LPARAM(0));
        }
    }
}

/// What the service's thread keeps.
struct Local {
    shared: Arc<Shared>,
    host: WindowsHost,
    switches: Switches,
    overlay: Overlay,
    drag: Option<Drag>,
    timer: usize,
    picker: Option<Picker>,
}

fn run(shared: Arc<Shared>, ready: &mpsc::Sender<u32>) {
    screen::per_monitor();
    let mut message = MSG::default();
    unsafe {
        // Creates the message queue, so nothing posted from now on is lost.
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(GetCurrentThreadId());
    }
    let mut local = Local {
        shared,
        host: WindowsHost::default(),
        switches: Switches::default(),
        overlay: Overlay::default(),
        drag: None,
        timer: 0,
        picker: None,
    };
    let _ = catch_unwind(AssertUnwindSafe(|| local.apply()));
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if message.hwnd.is_invalid() {
            let _ = catch_unwind(AssertUnwindSafe(|| local.on_message(&message)));
        } else {
            unsafe { DispatchMessageW(&message) };
        }
    }
    // Everything off, in this thread, which is the only one that can.
    local.end_drag();
    let nothing = ToolsSettings { always_on_top: false, color_picker: false, text_extractor: false, ..ToolsSettings::default() };
    local.switches.apply(&Wanted { settings: nothing, awake: false }, &mut local.host);
}

impl Local {
    fn on_message(&mut self, message: &MSG) {
        let window = HWND(message.wParam.0 as *mut _);
        match message.message {
            APPLY => self.apply(),
            PICK_COLOR => self.pick(Kind::Color),
            EXTRACT_TEXT => self.pick(Kind::Area),
            WM_HOTKEY => match Shortcut::ALL.into_iter().find(|shortcut| shortcut.id() as usize == message.wParam.0) {
                Some(Shortcut::AlwaysOnTop) => {
                    if let Some(what) = pin::toggle(unsafe { GetForegroundWindow() }) {
                        (self.shared.callbacks.message)(what);
                    }
                }
                Some(Shortcut::ColorPicker) => self.pick(Kind::Color),
                Some(Shortcut::TextExtractor) => self.pick(Kind::Area),
                None => {}
            },
            MOVE_BEGAN if self.switches.zones && !zones::resizing() => {
                self.end_drag();
                self.drag = Some(Drag::new(window.0 as isize));
                self.timer = unsafe { SetTimer(None, 0, TRACK_EVERY, None) };
            }
            MOVE_ENDED if self.drag.as_ref().is_some_and(|drag| drag.window == window.0 as isize) => {
                let target = self.drag.as_ref().and_then(Drag::target);
                self.end_drag();
                if let Some(target) = target {
                    self.drop_into(window, target);
                }
            }
            WM_TIMER if self.timer != 0 && message.wParam.0 == self.timer => self.track(),
            _ => {}
        }
    }

    fn apply(&mut self) {
        let wanted = lock(&self.shared.wanted).clone();
        let snapshot = self.switches.apply(&wanted, &mut self.host);
        if !self.switches.zones {
            self.end_drag();
            self.overlay.close();
        }
        self.shared.publish(snapshot);
    }

    fn track(&mut self) {
        let Some(drag) = &mut self.drag else { return };
        let layout = lock(&self.shared.wanted).settings.zones;
        let now = zones::moment(HWND(drag.window as *mut _));
        if drag.track(layout, now, zones::work_area_at) {
            self.overlay.show(drag.shown(), *lock(&self.shared.accent));
        } else {
            self.end_drag();
        }
    }

    fn end_drag(&mut self) {
        self.drag = None;
        self.overlay.show(None, 0);
        if self.timer != 0 {
            unsafe {
                let _ = KillTimer(None, self.timer);
            }
            self.timer = 0;
        }
    }

    /// Fits the window on a thread nobody waits for: its program has to answer, and it may hang.
    fn drop_into(&self, window: HWND, target: zones::Area) {
        let (window, message) = (window.0 as isize, self.shared.callbacks.message.clone());
        let _ = std::thread::Builder::new().name("Window zone drop".into()).spawn(move || {
            screen::per_monitor();
            if let Err(problem) = zones::fit(HWND(window as *mut _), target) {
                message(problem);
            }
        });
    }

    /// Only one picker at a time. The color picker's shortcut pressed again takes the color, so it works without a click.
    fn pick(&mut self, kind: Kind) {
        if let Some(picker) = self.picker.as_ref().filter(|picker| !picker.is_over()) {
            if picker.kind == kind && kind == Kind::Color {
                picker.accept();
            }
            return;
        }
        let (accent, message) = (*lock(&self.shared.accent), self.shared.callbacks.message.clone());
        self.picker = Picker::start(kind, accent, move |picked| {
            message(&match picked {
                Ok(Picked::Color(color)) => color_message(color, clipboard::copy(&hex(color))),
                Ok(Picked::Area(picture)) => match ocr::read(&picture) {
                    Ok(text) if text.is_empty() => "No text found in that area.".into(),
                    Ok(text) => text_message(&text, clipboard::copy(&text)),
                    Err(problem) => problem.into(),
                },
                Err(problem) => problem.into(),
            });
        });
        if self.picker.is_none() {
            (self.shared.callbacks.message)("Picking from the screen failed.");
        }
    }
}

fn color_message(color: u32, copied: bool) -> String {
    // The color is worth knowing even when another program kept the clipboard.
    if copied { format!("{} copied", hex(color)) } else { hex(color) }
}

fn text_message(text: &str, copied: bool) -> String {
    match text.chars().count() {
        _ if !copied => "The clipboard is busy; try again.".into(),
        1 => "1 character copied".into(),
        count => format!("{count} characters copied"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::KeyRemap;

    #[derive(Default)]
    struct FakeWindows {
        calls: Vec<String>,
        refuses: bool,
    }

    impl FakeWindows {
        fn note(&mut self, call: String, on: bool) -> bool {
            self.calls.push(call);
            !(on && self.refuses)
        }

        fn taken(&mut self) -> Vec<String> {
            std::mem::take(&mut self.calls)
        }
    }

    impl Host for FakeWindows {
        fn shortcut(&mut self, shortcut: Shortcut, on: bool) -> bool {
            self.note(format!("{shortcut:?} {on}"), on)
        }
        fn zones(&mut self, on: bool) -> bool {
            self.note(format!("zones {on}"), on)
        }
        fn remaps(&mut self, remaps: &KeyRemaps) -> bool {
            self.note(format!("{} remaps", remaps.len()), !remaps.is_empty())
        }
        fn awake(&mut self, on: bool) -> bool {
            self.note(format!("awake {on}"), on)
        }
    }

    fn wanted(remaps: &[KeyRemap]) -> Wanted {
        let settings = ToolsSettings {
            color_picker: false,
            zones: WindowZonesLayout::Grid,
            remaps: KeyRemaps::new(remaps.iter().copied()),
            ..ToolsSettings::default()
        };
        Wanted { settings, awake: true }
    }

    #[test]
    fn only_what_changed_is_switched() {
        let (mut switches, mut windows) = (Switches::default(), FakeWindows::default());
        let all = wanted(&[KeyRemap { from: 0x14, to: 0x1B }]);
        let snapshot = switches.apply(&all, &mut windows);
        assert_eq!(snapshot, ToolsSnapshot { awake: true, ..ToolsSnapshot::default() });
        assert_eq!(windows.taken(), ["AlwaysOnTop true", "TextExtractor true", "zones true", "1 remaps", "awake true"]);
        switches.apply(&all, &mut windows);
        assert!(windows.taken().is_empty());

        // Another layout needs no new hook: it is read during the drag.
        let mut next = all.clone();
        next.settings.zones = WindowZonesLayout::Focus;
        next.settings.text_extractor = false;
        next.awake = false;
        assert!(!switches.apply(&next, &mut windows).awake);
        assert_eq!(windows.taken(), ["TextExtractor false", "awake false"]);
        next.settings.remaps = KeyRemaps::default();
        next.settings.zones = WindowZonesLayout::Off;
        switches.apply(&next, &mut windows);
        assert_eq!(windows.taken(), ["zones false", "0 remaps"]);
    }

    #[test]
    fn what_windows_refuses_is_said_and_tried_again() {
        let (mut switches, mut windows) = (Switches::default(), FakeWindows { refuses: true, ..FakeWindows::default() });
        let all = wanted(&[KeyRemap { from: 0x14, to: 0x1B }]);
        let refused = ToolsSnapshot {
            always_on_top: Some(TAKEN),
            color_picker: None,
            text_extractor: Some(TAKEN),
            zones: Some(NO_ZONES),
            remaps: Some(NO_REMAPS),
            keep_awake: Some(NO_AWAKE),
            awake: false,
        };
        assert_eq!(switches.apply(&all, &mut windows), refused);
        assert_eq!(switches.apply(&all, &mut windows), refused);
        assert_eq!(windows.taken().len(), 10);
        windows.refuses = false;
        assert_eq!(switches.apply(&all, &mut windows), ToolsSnapshot { awake: true, ..ToolsSnapshot::default() });
    }

    #[test]
    fn the_person_is_told_what_was_copied() {
        assert_eq!((color_message(0xF7_6F53, true).as_str(), color_message(0x01_0203, false).as_str()), ("#F76F53 copied", "#010203"));
        assert_eq!((text_message("é", true).as_str(), text_message("four", true).as_str()), ("1 character copied", "4 characters copied"));
        assert_eq!(text_message("four", false), "The clipboard is busy; try again.");
    }

    /// Everything is off, so nothing is asked of Windows.
    #[test]
    fn the_service_starts_and_stops() {
        let off = ToolsSettings { always_on_top: false, color_picker: false, text_extractor: false, ..ToolsSettings::default() };
        let callbacks = ToolsCallbacks { changed: Arc::new(|| {}), message: Arc::new(|text| panic!("{text}")) };
        let service = ToolsService::start(off.clone(), 0, callbacks);
        service.apply(off);
        service.set_accent(1);
        assert_eq!(service.snapshot(), ToolsSnapshot::default());
        drop(service);
    }
}

//! Tells the taskbar service when something its looks depend on may have changed. Nothing is polled.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use soltex_win::wide;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::GUID_POWER_SAVING_STATUS;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, ChangeWindowMessageFilterEx, CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow,
    DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GA_ROOT, GetAncestor, GetMessageW, MSG, MSGFLT_ALLOW,
    OBJID_WINDOW, PBT_POWERSETTINGCHANGE, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, WINEVENT_OUTOFCONTEXT,
    WM_APP, WM_DISPLAYCHANGE, WM_DWMCOLORIZATIONCOLORCHANGED, WM_POWERBROADCAST, WM_SETTINGCHANGE, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use crate::probe::hwnd;
use crate::states::EventKinds;

/// What may have changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    /// A window, the battery saver or the displays.
    States,
    /// Explorer started a new taskbar.
    TaskbarCreated,
    /// Windows' colours.
    Colors,
}

type Notify = Arc<dyn Fn(Signal) + Send + Sync>;

const REWATCH: u32 = WM_APP;
const QUIT: u32 = WM_APP + 1;

#[derive(Default)]
struct Shared {
    wanted: Mutex<(EventKinds, bool)>,
    hooks: AtomicUsize,
    battery: AtomicBool,
}

/// Watches from a thread of its own, through a window that is never shown.
pub(crate) struct Watcher {
    thread: Option<JoinHandle<()>>,
    window: isize,
    shared: Arc<Shared>,
}

/// What the watching thread keeps; only that thread touches it.
struct Local {
    notify: Notify,
    shared: Arc<Shared>,
    taskbar_created: u32,
    kinds: EventKinds,
    hooks: Vec<HWINEVENTHOOK>,
    battery: Option<HPOWERNOTIFY>,
}

thread_local! {
    static LOCAL: RefCell<Option<Local>> = const { RefCell::new(None) };
}

impl Watcher {
    /// `None` when Windows would not create the window.
    pub fn start(notify: Notify) -> Option<Self> {
        let shared = Arc::new(Shared::default());
        let (send, receive) = mpsc::channel();
        let theirs = shared.clone();
        let thread = std::thread::Builder::new().name("Taskbar events".into()).spawn(move || run(notify, theirs, send)).ok()?;
        let window = receive.recv_timeout(Duration::from_secs(5)).unwrap_or(0);
        if window == 0 {
            return None;
        }
        Some(Self { thread: Some(thread), window, shared })
    }

    /// Hooks exactly the events asked for and drops the rest.
    pub fn watch(&self, kinds: EventKinds, battery: bool) {
        *self.shared.wanted.lock().unwrap_or_else(PoisonError::into_inner) = (kinds, battery);
        self.post(REWATCH);
    }

    fn post(&self, message: u32) {
        unsafe {
            let _ = PostMessageW(Some(hwnd(self.window)), message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.post(QUIT);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(notify: Notify, shared: Arc<Shared>, ready: mpsc::Sender<isize>) {
    unsafe {
        let class = wide(format!("SoltexTaskbarEvents{}", std::process::id()));
        let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let registration = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        // Fails when a watcher ran before in this process; its class is the same.
        RegisterClassW(&registration);
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        LOCAL.set(Some(Local { notify, shared, taskbar_created, kinds: EventKinds::NONE, hooks: Vec::new(), battery: None }));
        // A top-level window, because message-only windows get no broadcasts.
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            w!("Soltex"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        );
        let Ok(window) = window else {
            let _ = ready.send(0);
            return;
        };
        // Lets Explorer's message through when the app runs with more rights than Explorer.
        let _ = ChangeWindowMessageFilterEx(window, taskbar_created, MSGFLT_ALLOW, None);
        let _ = ready.send(window.0 as isize);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
        LOCAL.set(None);
    }
}

fn notify(signal: Signal) {
    let notify = LOCAL.with(|local| local.try_borrow().ok()?.as_ref().map(|local| local.notify.clone()));
    if let Some(notify) = notify {
        notify(signal);
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let created = LOCAL.with(|local| local.try_borrow().ok()?.as_ref().map(|local| (local.taskbar_created, local.kinds.any())));
        let (taskbar_created, watching) = created.unwrap_or_default();
        match message {
            REWATCH => rewatch(window),
            QUIT => unsafe {
                stop();
                let _ = DestroyWindow(window);
                PostQuitMessage(0);
            },
            WM_POWERBROADCAST if wparam.0 as u32 == PBT_POWERSETTINGCHANGE => notify(Signal::States),
            // Taskbars come and go with the displays.
            WM_DISPLAYCHANGE if watching => notify(Signal::States),
            WM_DWMCOLORIZATIONCOLORCHANGED => notify(Signal::Colors),
            // SAFETY: Windows passes a string with this message, or nothing.
            WM_SETTINGCHANGE if lparam.0 != 0 && unsafe { is_text(PCWSTR(lparam.0 as *const u16), "ImmersiveColorSet") } => {
                notify(Signal::Colors)
            }
            message if message == taskbar_created && message != 0 => notify(Signal::TaskbarCreated),
            _ => {}
        }
    }));
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Compares without reading past the expected length.
///
/// # Safety
/// `text` must point to a string ending in a zero.
unsafe fn is_text(text: PCWSTR, expected: &str) -> bool {
    let mut at = text.0;
    for unit in expected.encode_utf16().chain([0]) {
        // SAFETY: every unit before this one matched, so the string has not ended yet.
        unsafe {
            if *at != unit {
                return false;
            }
            at = at.add(1);
        }
    }
    true
}

/// (first, last) event numbers for what is watched.
fn ranges(kinds: EventKinds) -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    if kinds.foreground {
        // Start and Search hide by cloaking.
        ranges.extend([(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND), (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED)]);
        if !kinds.windows {
            // Task View may hide its window rather than cloak it, and stay the foreground window.
            ranges.push((EVENT_OBJECT_HIDE, EVENT_OBJECT_HIDE));
        }
    }
    if kinds.windows {
        ranges.extend([
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ]);
    }
    ranges
}

fn rewatch(window: HWND) {
    LOCAL.with(|local| {
        let Ok(mut local) = local.try_borrow_mut() else { return };
        let Some(local) = local.as_mut() else { return };
        let (kinds, battery) = *local.shared.wanted.lock().unwrap_or_else(PoisonError::into_inner);
        unsafe {
            if kinds != local.kinds || kinds.any() == local.hooks.is_empty() {
                for hook in local.hooks.drain(..) {
                    let _ = UnhookWinEvent(hook);
                }
                local.kinds = kinds;
                local.hooks.extend(
                    ranges(kinds)
                        .into_iter()
                        .map(|(first, last)| SetWinEventHook(first, last, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT))
                        .filter(|hook| !hook.is_invalid()),
                );
            }
            if battery && local.battery.is_none() {
                local.battery =
                    RegisterPowerSettingNotification(HANDLE(window.0), &GUID_POWER_SAVING_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE).ok();
            } else if !battery && let Some(registered) = local.battery.take() {
                let _ = UnregisterPowerSettingNotification(registered);
            }
        }
        local.shared.hooks.store(local.hooks.len(), Ordering::Relaxed);
        local.shared.battery.store(local.battery.is_some(), Ordering::Relaxed);
    });
}

fn stop() {
    LOCAL.with(|local| {
        let Ok(mut local) = local.try_borrow_mut() else { return };
        let Some(local) = local.as_mut() else { return };
        unsafe {
            for hook in local.hooks.drain(..) {
                let _ = UnhookWinEvent(hook);
            }
            if let Some(registered) = local.battery.take() {
                let _ = UnregisterPowerSettingNotification(registered);
            }
        }
    });
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, _event: u32, window: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    // Whole windows only: the pointer's own moves come through here too.
    if window.is_invalid() || object != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 {
        return;
    }
    let _ = catch_unwind(|| {
        // Top-level windows only. One that is gone by now still counts: it was probably closed.
        let root = unsafe { GetAncestor(window, GA_ROOT) };
        if root.is_invalid() || root == window {
            notify(Signal::States);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn settled(watcher: &Watcher, hooks: usize, battery: bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if watcher.shared.hooks.load(Ordering::Relaxed) == hooks && watcher.shared.battery.load(Ordering::Relaxed) == battery {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn hooks_only_what_is_asked_for() {
        let foreground = EventKinds { foreground: true, windows: false };
        let both = EventKinds { foreground: true, windows: true };
        assert_eq!((ranges(EventKinds::NONE).len(), ranges(foreground).len(), ranges(both).len()), (0, 3, 5));

        let watcher = Watcher::start(Arc::new(|_| {})).unwrap();
        for (kinds, battery, hooks) in
            [(EventKinds::NONE, false, 0), (foreground, false, 3), (both, true, 5), (foreground, true, 3), (EventKinds::NONE, false, 0)]
        {
            watcher.watch(kinds, battery);
            assert!(settled(&watcher, hooks, battery), "{kinds:?}");
        }
    }

    #[test]
    fn a_new_taskbar_and_new_colours_are_told_apart() {
        let (send, receive) = mpsc::channel();
        let send = Mutex::new(send);
        let watcher = Watcher::start(Arc::new(move |signal| {
            let _ = send.lock().unwrap().send(signal);
        }))
        .unwrap();
        // Sent to this window alone; other programs hear nothing.
        let created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        watcher.post(created);
        let next = |wanted| (0..20).any(|_| receive.recv_timeout(Duration::from_secs(5)) == Ok(wanted));
        assert!(next(Signal::TaskbarCreated));
        watcher.post(WM_DWMCOLORIZATIONCOLORCHANGED);
        assert!(next(Signal::Colors));
        unsafe {
            assert!(is_text(w!("ImmersiveColorSet"), "ImmersiveColorSet"));
            assert!(!is_text(w!("Immersive"), "ImmersiveColorSet") && !is_text(w!("ImmersiveColorSets"), "ImmersiveColorSet"));
        }
    }
}

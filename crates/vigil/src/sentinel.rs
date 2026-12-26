//! Vigil's watch thread. It owns the keyboard and mouse hooks and its own message loop, so it keeps working even if the lock's own
//! thread stalls. Every 100 ms it also checks which desktop has input (Ctrl+Alt+Del, UAC and the Windows lock switch away from the
//! ordinary one), and whether Windows is locked.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SetTimer,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT, WM_TIMER,
};

use crate::input::{Filter, Input, Verdict};
use crate::power::Power;
use crate::remote::Remote;
use crate::typist::Typist;
use crate::win::guarded;

/// What the watch thread sees. Called on it, so nothing here may take long: every key waits.
pub(crate) trait Watcher: Send + Sync {
    fn input(&self, input: Input);
    /// Ctrl+Alt+Del, UAC or the Windows lock took the screen.
    fn secure_desktop(&self);
    /// Windows was locked, or the owner signed in to it.
    fn session_lock(&self, locked: bool);
    /// Every 100 ms.
    fn tick(&self);
}

/// How things are, for other threads.
#[derive(Default)]
struct State {
    disarmed: AtomicBool,
    caps: AtomicBool,
    secure: AtomicBool,
}

pub(crate) struct Sentinel {
    thread: u32,
    state: Arc<State>,
    ended: Mutex<Receiver<()>>,
}

/// What the watch thread keeps to itself.
struct Post {
    filter: Filter,
    watcher: Arc<dyn Watcher>,
    power: Arc<dyn Power>,
    state: Arc<State>,
    windows_locked: Option<bool>,
    polls: u32,
}

thread_local! {
    static POST: RefCell<Option<Post>> = const { RefCell::new(None) };
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

impl Sentinel {
    /// From when this returns, no key or click reaches anything else. `words` is the keyboard to read a word password with, if the
    /// owner has one instead of a PIN.
    pub(crate) fn start(
        watcher: Arc<dyn Watcher>,
        power: Arc<dyn Power>,
        remote: Arc<Remote>,
        words: Option<Option<String>>,
    ) -> Result<Self, String> {
        let state = Arc::new(State::default());
        let (ready, is_ready) = channel();
        let (ending, ended) = channel();
        let theirs = state.clone();
        let failed = |code: i32| format!("Vigil could not install its keyboard and mouse guard (error {code}).");
        std::thread::Builder::new()
            .name("Vigil sentinel".into())
            .spawn(move || {
                let _ending = ending; // dropped when this ends, which is what tells
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                let mut filter = Filter::new(remote, words.map(|keyboard| Typist::start(keyboard.as_deref())));
                let mut pointer = POINT::default();
                let known = unsafe { GetCursorPos(&mut pointer) }.is_ok();
                filter.arm(known.then_some((pointer.x, pointer.y)));
                theirs.caps.store(filter.caps(), Relaxed);
                POST.set(Some(Post { filter, watcher, power, state: theirs, windows_locked: None, polls: 0 }));
                let hooks = install();
                let _ = ready.send(hooks.as_ref().map(|_| unsafe { GetCurrentThreadId() }).map_err(|error| error.code().0 & 0xFFFF));
                if hooks.is_ok() {
                    listen();
                }
                drop(hooks);
                POST.set(None);
            })
            .map_err(|error| failed(error.raw_os_error().unwrap_or(0)))?;
        match is_ready.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(thread)) => Ok(Self { thread, state, ended: Mutex::new(ended) }),
            Ok(Err(code)) => Err(failed(code)),
            Err(_) => {
                state.disarmed.store(true, Relaxed); // if it does come up after all
                Err(failed(0))
            }
        }
    }

    /// Every key and click goes where it would without Vigil.
    pub(crate) fn disarm(&self) {
        self.state.disarmed.store(true, Relaxed);
    }

    pub(crate) fn caps_lock(&self) -> bool {
        self.state.caps.load(Relaxed)
    }
}

impl Drop for Sentinel {
    fn drop(&mut self) {
        self.disarm();
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        // It answers at once, unless Windows is keeping it. That holds nobody up.
        let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = ended.recv_timeout(Duration::from_secs(2));
    }
}

fn install() -> windows::core::Result<(Hook, Hook)> {
    unsafe {
        let module = GetModuleHandleW(None)?.into();
        let keyboard = Hook(SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module), 0)?);
        let mouse = Hook(SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(module), 0)?);
        Ok((keyboard, mouse))
    }
}

fn listen() {
    let mut message = MSG::default();
    unsafe {
        SetTimer(None, 0, 100, None);
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.message == WM_TIMER && message.hwnd.is_invalid() {
                guarded((), poll);
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

impl Post {
    fn act(&mut self, decide: impl FnOnce(&mut Filter) -> Verdict) -> bool {
        if self.state.disarmed.load(Relaxed) {
            return false;
        }
        let verdict = decide(&mut self.filter);
        self.state.caps.store(self.filter.caps(), Relaxed);
        if let Some(input) = verdict.input {
            self.watcher.input(input);
        }
        verdict.keep
    }

    /// Windows' lock and its secure desktops, seen since last time.
    fn look(&mut self) -> (bool, Option<bool>) {
        let secure = self.power.secure_desktop().is_some();
        let newly_secure = secure && !self.state.secure.swap(secure, Relaxed);
        self.state.secure.store(secure, Relaxed);
        self.polls += 1;
        let mut changed = None;
        if self.polls.is_multiple_of(2) {
            let locked = self.power.session_locked();
            self.filter.look(locked);
            if let Some(now) = locked
                && self.windows_locked != locked
            {
                let first = self.windows_locked.is_none();
                self.windows_locked = locked;
                changed = (!first || now).then_some(now);
            }
        }
        (newly_secure, changed)
    }
}

fn poll() {
    // The watcher is called with nothing borrowed: Windows can deliver a hook inside any call it makes.
    let Some((watcher, (secure, locked))) = POST.with_borrow_mut(|post| post.as_mut().map(|post| (post.watcher.clone(), post.look())))
    else {
        return;
    };
    if secure {
        watcher.secure_desktop();
    }
    if let Some(locked) = locked {
        watcher.session_lock(locked);
    }
    watcher.tick();
}

/// A key or click that comes while another is being looked at can't be looked at too. It's kept: better lost than let through.
fn decide(decide: impl FnOnce(&mut Filter) -> Verdict) -> bool {
    guarded(true, || {
        POST.with(|post| match post.try_borrow_mut() {
            Ok(mut post) => post.as_mut().is_some_and(|post| post.act(decide)),
            Err(_) => true,
        })
    })
}

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && decide(|filter| filter.key(unsafe { &*(data.0 as *const KBDLLHOOKSTRUCT) })) {
        return LRESULT(1);
    }
    unsafe { CallNextHookEx(None, code, message, data) }
}

unsafe extern "system" fn on_mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && decide(|filter| filter.mouse(message.0 as u32, unsafe { &*(data.0 as *const MSLLHOOKSTRUCT) })) {
        return LRESULT(1);
    }
    unsafe { CallNextHookEx(None, code, message, data) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[derive(Default)]
    struct Pretend {
        locked: Mutex<Option<bool>>,
        secure: AtomicBool,
    }

    impl Power for Pretend {
        fn lock_windows(&self, _: &str) {}
        fn shut_down(&self, _: &str) {}
        fn sign_out(&self, _: &str) {}
        fn session_locked(&self) -> Option<bool> {
            *self.locked.lock().unwrap()
        }
        fn secure_desktop(&self) -> Option<String> {
            self.secure.load(Relaxed).then(|| "Winlogon".into())
        }
        fn uac_prompt(&self) -> bool {
            false
        }
        fn pointer(&self, _: bool) -> bool {
            true
        }
    }

    #[derive(Default)]
    struct Seen {
        secure: AtomicU32,
        locks: Mutex<Vec<bool>>,
    }

    impl Watcher for Seen {
        fn input(&self, _: Input) {}
        fn secure_desktop(&self) {
            self.secure.fetch_add(1, Relaxed);
        }
        fn session_lock(&self, locked: bool) {
            self.locks.lock().unwrap().push(locked);
        }
        fn tick(&self) {}
    }

    /// The watching itself, without a hook anywhere.
    #[test]
    fn says_each_change_once() {
        let (power, seen) = (Arc::new(Pretend::default()), Arc::new(Seen::default()));
        let filter = Filter::new(Remote::new(false), None);
        POST.set(Some(Post { filter, watcher: seen.clone(), power: power.clone(), state: Arc::default(), windows_locked: None, polls: 0 }));
        let look = |locked: Option<bool>, secure: bool| {
            *power.locked.lock().unwrap() = locked;
            power.secure.store(secure, Relaxed);
            for _ in 0..4 {
                poll();
            }
        };
        look(Some(false), false); // as it should be: nothing to say
        look(None, true);
        look(None, false);
        look(Some(true), true);
        look(Some(true), true);
        look(Some(false), false);
        POST.set(None);
        assert_eq!(seen.secure.load(Relaxed), 2);
        assert_eq!(*seen.locks.lock().unwrap(), [true, false]);
    }

    #[test]
    fn locked_from_the_start_counts() {
        let (power, seen) = (Arc::new(Pretend::default()), Arc::new(Seen::default()));
        *power.locked.lock().unwrap() = Some(true);
        let filter = Filter::new(Remote::new(false), None);
        POST.set(Some(Post { filter, watcher: seen.clone(), power, state: Arc::default(), windows_locked: None, polls: 1 }));
        poll();
        POST.set(None);
        assert_eq!(*seen.locks.lock().unwrap(), [true]);
    }
}

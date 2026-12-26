//! Key remapping: a low-level keyboard hook on a thread of its own turns a remapped key's presses into its target's, or
//! into nothing. It is installed only while a remap is in use.
//!
//! Keys other programs send (remote control, macros, this hook itself) are left alone, so a remap never loops and a remote
//! helper's keys arrive as typed. Every target the hook presses is remembered until it is released, so none is ever left
//! held down: it goes up with its key, when the remap changes or ends, and when the key's own release was out of sight,
//! which happens over administrator windows, the lock screen and Ctrl+Alt+Del.

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, SetThreadPriority,
    THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_LCONTROL, VK_MENU, VK_RMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND, GetMessageW, GetWindowThreadProcessId, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_KEYUP, WM_QUIT, WM_SYSKEYUP,
};
use windows::core::{Owned, PCWSTR};

use crate::keys;
use crate::lock;
use crate::settings::KeyRemaps;

/// Source key to target key; 0 turns the source off.
type Map = HashMap<u16, u16>;

fn map_of(remaps: &KeyRemaps) -> Map {
    remaps.iter().filter(|remap| remap.is_chosen()).map(|remap| (remap.from, remap.to)).collect()
}

/// The left Ctrl Windows makes up in front of AltGr on keyboards that have one.
const ALTGR_CTRL_SCAN: u32 = 0x21D;

#[derive(Clone, Copy, Debug)]
struct Press {
    key: u16,
    scan: u32,
    up: bool,
    injected: bool,
    /// Ctrl and Alt are down.
    ctrl_alt: bool,
}

/// A key to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    key: u16,
    up: bool,
}

/// What a key press leads to.
#[derive(Debug, Default, PartialEq, Eq)]
struct Answer {
    /// The press goes no further.
    swallow: bool,
    send: Vec<Stroke>,
}

/// Decides what happens to each key. Only the hook thread uses it.
#[derive(Default)]
struct Remapper {
    map: Map,
    /// Source keys whose press was swallowed and that are still down, with the target pressed for them (0: none).
    held: Vec<(u16, u16)>,
    /// Focus is where the hook sees no keys, so a release may be missed.
    blind: bool,
    /// AltGr's own Ctrl was swallowed with it.
    altgr: bool,
}

impl Remapper {
    fn on_key(&mut self, press: Press) -> Answer {
        let pass = Answer::default();
        if press.injected {
            return pass;
        }
        if press.key == VK_LCONTROL.0 && press.scan == ALTGR_CTRL_SCAN {
            // Part of a press of AltGr, not of the left Ctrl key: it shares Right Alt's fate.
            let swallow = if press.up { std::mem::take(&mut self.altgr) } else { self.map.contains_key(&VK_RMENU.0) };
            self.altgr = swallow && !press.up;
            return Answer { swallow, send: Vec::new() };
        }
        let held = self.held.iter().position(|(source, _)| *source == press.key);
        if press.up {
            // The release of a press the hook let through goes through too.
            let Some(index) = held else { return pass };
            let (_, target) = self.held.swap_remove(index);
            self.blind &= !self.held.is_empty();
            return Answer { swallow: true, send: self.release(target) };
        }
        let target = self.map.get(&press.key).copied();
        let Some(target) = target.filter(|_| !(press.ctrl_alt && press.key == VK_DELETE.0)) else {
            // Ctrl+Alt+Del always stays what it is.
            let send = held.map(|index| self.held.swap_remove(index)).map_or_else(Vec::new, |(_, target)| self.release(target));
            return Answer { swallow: false, send };
        };
        let previous = held.map(|index| std::mem::replace(&mut self.held[index].1, target));
        if held.is_none() {
            self.held.push((press.key, target));
        }
        let mut send = previous.filter(|previous| *previous != target).map_or_else(Vec::new, |previous| self.release(previous));
        if target != 0 {
            send.push(Stroke { key: target, up: false });
        }
        Answer { swallow: true, send }
    }

    /// Takes over changed remaps and releases every target pressed for one that is gone.
    fn set(&mut self, map: Map) -> Vec<Stroke> {
        self.map = map;
        let mut gone = Vec::new();
        for (source, target) in &mut self.held {
            if self.map.get(source) != Some(target) {
                gone.push(std::mem::take(target));
            }
        }
        gone.into_iter().flat_map(|target| self.release(target)).collect()
    }

    /// `visible`: the hook sees keys typed into the window that now has the focus.
    fn on_focus(&mut self, visible: bool) -> Vec<Stroke> {
        if self.held.is_empty() {
            self.blind = false;
        } else if !visible {
            self.blind = true;
        } else if self.blind {
            return self.release_all();
        }
        Vec::new()
    }

    /// The lock screen, Ctrl+Alt+Del or an administrator prompt came or went. The first switch only notes that a release
    /// may be missed. Coming back, this answers what to release, and [`Self::release_all`] forgets it once Windows took it.
    fn on_desktop_switch(&mut self) -> Vec<Stroke> {
        let back = std::mem::replace(&mut self.blind, !self.held.is_empty());
        if back { self.pressed() } else { Vec::new() }
    }

    /// The release of every target now held down.
    fn pressed(&self) -> Vec<Stroke> {
        let mut targets: Vec<u16> = self.held.iter().map(|(_, target)| *target).filter(|target| *target != 0).collect();
        targets.sort_unstable();
        targets.dedup();
        targets.into_iter().map(|key| Stroke { key, up: true }).collect()
    }

    fn release_all(&mut self) -> Vec<Stroke> {
        let strokes = self.pressed();
        self.held.clear();
        (self.blind, self.altgr) = (false, false);
        strokes
    }

    /// The release of a target, unless another key still holds it.
    fn release(&self, target: u16) -> Vec<Stroke> {
        let needed = target == 0 || self.held.iter().any(|(_, other)| *other == target);
        if needed { Vec::new() } else { vec![Stroke { key: target, up: true }] }
    }
}

/// The scan code and extended flag sent with a key, so programs that read scan codes (games, remote and virtual machine
/// consoles, web pages) recognise it.
fn scan_code(key: u16) -> (u16, bool) {
    // 0xE0nn for extended keys, 0xE11D for Pause.
    let code = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC_EX) };
    match code >> 8 {
        0xE1 => (0x45, keys::is_extended(key)), // Pause arrives as 0x45, not extended
        prefix => ((code & 0xFF) as u16, prefix == 0xE0 || keys::is_extended(key)),
    }
}

/// False when Windows took none of them, as while the lock screen is up.
fn send(strokes: &[Stroke]) -> bool {
    let inputs: Vec<INPUT> = strokes
        .iter()
        .map(|stroke| {
            let (scan, extended) = scan_code(stroke.key);
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if stroke.up {
                flags |= KEYEVENTF_KEYUP;
            }
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let key = KEYBDINPUT { wVk: VIRTUAL_KEY(stroke.key), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 };
            INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } }
        })
        .collect();
    inputs.is_empty() || unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) } != 0
}

const CHANGED: u32 = WM_APP;
/// Windows' own limit for an app without administrator rights.
const MEDIUM_INTEGRITY: u32 = 0x2000;

struct Local {
    remapper: Remapper,
    /// This program's integrity level: windows above it hide their keys from the hook.
    integrity: u32,
}

thread_local! {
    static LOCAL: RefCell<Option<Local>> = const { RefCell::new(None) };
}

/// Runs `change` on this thread's remapper, then sends what it answers with the remapper free again: sending runs the hook.
fn with_remapper<T>(change: impl FnOnce(&mut Local) -> T) -> Option<T> {
    LOCAL.with(|local| local.try_borrow_mut().ok()?.as_mut().map(change))
}

/// The running hook. Dropping it releases what it holds down and removes it.
pub(crate) struct KeyHook {
    map: Arc<Mutex<Map>>,
    thread: u32,
    join: Option<JoinHandle<()>>,
}

impl KeyHook {
    /// Applies the remaps to `hook`, starting or ending it as needed. False when Windows refused the hook.
    pub fn apply(hook: &mut Option<Self>, remaps: &KeyRemaps) -> bool {
        let map = map_of(remaps);
        if map.is_empty() {
            *hook = None;
            return true;
        }
        if hook.as_ref().is_some_and(|hook| hook.join.as_ref().is_some_and(|thread| !thread.is_finished())) {
            if let Some(hook) = hook {
                *lock(&hook.map) = map;
                hook.post(CHANGED);
            }
            return true;
        }
        *hook = Self::start(map);
        hook.is_some()
    }

    fn start(map: Map) -> Option<Self> {
        let map = Arc::new(Mutex::new(map));
        let theirs = map.clone();
        let (ready, started) = mpsc::channel();
        let join = std::thread::Builder::new().name("Key remapping".into()).spawn(move || run(&theirs, &ready)).ok()?;
        let thread = started.recv_timeout(Duration::from_secs(5)).ok()?;
        Some(Self { map, thread, join: Some(join) })
    }

    fn post(&self, message: u32) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for KeyHook {
    fn drop(&mut self) {
        self.post(WM_QUIT);
        if let Some(thread) = self.join.take() {
            let _ = thread.join();
        }
    }
}

/// Takes the hooks away however the thread ends.
struct Hooks {
    keyboard: windows::Win32::UI::WindowsAndMessaging::HHOOK,
    events: Vec<HWINEVENTHOOK>,
}

impl Drop for Hooks {
    fn drop(&mut self) {
        unsafe {
            for event in self.events.drain(..) {
                let _ = UnhookWinEvent(event);
            }
            let _ = UnhookWindowsHookEx(self.keyboard);
        }
        // After unhooking: this thread reads no more messages, so the hook must not be asked about these keys.
        if let Some(strokes) = with_remapper(|local| local.remapper.release_all()) {
            send(&strokes);
        }
        LOCAL.set(None);
    }
}

fn run(map: &Mutex<Map>, ready: &mpsc::Sender<u32>) {
    unsafe {
        // Windows waits for the hook with every key, so it must not queue behind other work.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        // Creates the message queue, so the message that ends this thread can't be lost.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
        let remapper = Remapper { map: lock(map).clone(), ..Remapper::default() };
        LOCAL.set(Some(Local { remapper, integrity: integrity_of(std::process::id()).unwrap_or(MEDIUM_INTEGRITY) }));
        let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let Ok(keyboard) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module.into()), 0) else {
            return; // the channel closes, which tells the caller
        };
        let mut hooks = Hooks { keyboard, events: Vec::new() };
        for event in [EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_DESKTOPSWITCH] {
            hooks.events.push(SetWinEventHook(event, event, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT));
        }
        if ready.send(GetCurrentThreadId()).is_err() {
            return;
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.hwnd.is_invalid() && message.message == CHANGED {
                let map = lock(map).clone();
                if let Some(strokes) = with_remapper(|local| local.remapper.set(map)) {
                    send(&strokes);
                }
            }
        }
        drop(hooks);
    }
}

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: Windows passes this structure with every low-level keyboard message.
        let key = unsafe { &*(data.0 as *const KBDLLHOOKSTRUCT) };
        let swallow = catch_unwind(|| {
            let down = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0;
            let press = Press {
                key: key.vkCode as u16,
                scan: key.scanCode,
                up: matches!(message.0 as u32, WM_KEYUP | WM_SYSKEYUP),
                injected: key.flags.contains(LLKHF_INJECTED),
                ctrl_alt: key.vkCode == u32::from(VK_DELETE.0) && down(VK_CONTROL) && down(VK_MENU),
            };
            let answer = with_remapper(|local| local.remapper.on_key(press)).unwrap_or_default();
            send(&answer.send);
            answer.swallow
        });
        if swallow.unwrap_or(false) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, message, data) }
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, event: u32, window: HWND, _object: i32, _child: i32, _thread: u32, _time: u32) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if event == EVENT_SYSTEM_DESKTOPSWITCH {
            let strokes = with_remapper(|local| local.remapper.on_desktop_switch()).unwrap_or_default();
            if !strokes.is_empty() && send(&strokes) {
                with_remapper(|local| local.remapper.release_all());
            }
            return;
        }
        let nothing_held = with_remapper(|local| local.remapper.held.is_empty()).unwrap_or(true);
        let integrity = with_remapper(|local| local.integrity).unwrap_or(MEDIUM_INTEGRITY);
        let visible = nothing_held || can_see(window, integrity);
        if let Some(strokes) = with_remapper(|local| local.remapper.on_focus(visible)) {
            send(&strokes);
        }
    }));
}

/// The hook sees keys typed into `window`: not when its program runs above `own`, or when that can't be told.
fn can_see(window: HWND, own: u32) -> bool {
    let mut process = 0;
    if window.is_invalid() || unsafe { GetWindowThreadProcessId(window, Some(&mut process)) } == 0 || process == 0 {
        return true;
    }
    integrity_of(process).is_some_and(|level| level <= own)
}

/// A process's integrity level (0x2000 medium, 0x3000 high), or `None` when it can't be read.
pub(crate) fn integrity_of(process: u32) -> Option<u32> {
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?);
        let mut token = HANDLE::default();
        OpenProcessToken(*process, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned::new(token);
        let (mut label, mut length) = ([0_u64; 16], 0);
        GetTokenInformation(*token, TokenIntegrityLevel, Some(label.as_mut_ptr().cast()), size_of_val(&label) as u32, &mut length).ok()?;
        // SAFETY: Windows filled the buffer, which is large and aligned enough, with this structure and the SID it points to.
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        (count > 0).then(|| *GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::KeyRemap;

    const CAPS: u16 = 0x14;
    const ESC: u16 = 0x1B;
    const PAUSE: u16 = 0x13;
    const LEFT_CTRL: u16 = 0xA2;
    const RIGHT_ALT: u16 = 0xA5;
    const DELETE: u16 = 0x2E;

    fn remapper(pairs: &[(u16, u16)]) -> Remapper {
        Remapper { map: pairs.iter().copied().collect(), ..Remapper::default() }
    }

    fn press(key: u16, up: bool) -> Press {
        Press { key, scan: 0, up, injected: false, ctrl_alt: false }
    }

    fn sent(answer: &Answer) -> Vec<(u16, bool)> {
        answer.send.iter().map(|stroke| (stroke.key, stroke.up)).collect()
    }

    fn swallowed(strokes: &[(u16, bool)]) -> Answer {
        Answer { swallow: true, send: strokes.iter().map(|&(key, up)| Stroke { key, up }).collect() }
    }

    #[test]
    fn a_remapped_key_presses_repeats_and_releases_its_target() {
        let mut keys = remapper(&[(CAPS, ESC), (PAUSE, 0)]);
        assert_eq!(keys.on_key(press(CAPS, false)), swallowed(&[(ESC, false)]));
        assert_eq!(keys.on_key(press(CAPS, false)), swallowed(&[(ESC, false)]));
        assert_eq!(keys.on_key(press(CAPS, true)), swallowed(&[(ESC, true)]));
        assert_eq!(keys.on_key(press(PAUSE, false)), swallowed(&[]));
        assert_eq!(keys.on_key(press(PAUSE, true)), swallowed(&[]));
        assert_eq!(keys.on_key(press(0x41, false)), Answer::default());
        assert!(keys.held.is_empty());
    }

    #[test]
    fn injected_keys_pass_untouched() {
        let mut keys = remapper(&[(CAPS, ESC), (ESC, CAPS)]);
        for key in [CAPS, ESC, DELETE] {
            for up in [false, true] {
                assert_eq!(keys.on_key(Press { injected: true, ..press(key, up) }), Answer::default());
            }
        }
        // A remote helper's release doesn't end a press made on this keyboard.
        keys.on_key(press(CAPS, false));
        assert!(!keys.on_key(Press { injected: true, ..press(CAPS, true) }).swallow);
        assert_eq!(sent(&keys.on_key(press(CAPS, true))), [(ESC, true)]);
    }

    #[test]
    fn two_keys_can_share_a_target() {
        let mut keys = remapper(&[(CAPS, LEFT_CTRL), (PAUSE, LEFT_CTRL)]);
        keys.on_key(press(CAPS, false));
        keys.on_key(press(PAUSE, false));
        assert_eq!(keys.on_key(press(CAPS, true)), swallowed(&[]), "the other key still holds it");
        assert_eq!(keys.on_key(press(PAUSE, true)), swallowed(&[(LEFT_CTRL, true)]));
    }

    #[test]
    fn changing_a_remap_releases_what_it_held() {
        let mut keys = remapper(&[(CAPS, LEFT_CTRL)]);
        keys.on_key(press(CAPS, false));
        assert_eq!(keys.set(Map::from([(CAPS, LEFT_CTRL)])), [], "nothing changed for this key");
        assert_eq!(keys.set(Map::from([(CAPS, ESC)])), [Stroke { key: LEFT_CTRL, up: true }]);
        assert_eq!(keys.on_key(press(CAPS, false)), swallowed(&[(ESC, false)]));
        assert_eq!(keys.set(Map::new()), [Stroke { key: ESC, up: true }]);
        assert_eq!(keys.on_key(press(CAPS, true)), swallowed(&[]), "its press was swallowed, so its release is too");
        assert_eq!(keys.on_key(press(CAPS, false)), Answer::default());
    }

    #[test]
    fn a_key_already_down_when_its_remap_starts_still_comes_up() {
        let mut keys = remapper(&[]);
        assert_eq!(keys.on_key(press(LEFT_CTRL, false)), Answer::default());
        keys.set(Map::from([(LEFT_CTRL, ESC)]));
        assert_eq!(keys.on_key(press(LEFT_CTRL, true)), Answer::default(), "swallowing this would leave Ctrl down");
        assert!(keys.on_key(press(LEFT_CTRL, false)).swallow);
    }

    #[test]
    fn a_release_out_of_sight_is_made_up_for() {
        let mut keys = remapper(&[(CAPS, LEFT_CTRL)]);
        keys.on_key(press(CAPS, false));
        assert_eq!(keys.on_focus(true), [], "moving between ordinary windows changes nothing");
        assert_eq!(keys.on_focus(false), []);
        assert_eq!(keys.on_focus(true), [Stroke { key: LEFT_CTRL, up: true }]);
        assert!(keys.held.is_empty() && !keys.blind);

        // The lock screen and Ctrl+Alt+Del take the keys without a window coming to the front.
        keys.on_key(press(CAPS, false));
        assert_eq!(keys.on_desktop_switch(), []);
        assert_eq!(keys.on_desktop_switch(), [Stroke { key: LEFT_CTRL, up: true }], "back without a window coming to the front");
        assert_eq!(keys.on_focus(true), [Stroke { key: LEFT_CTRL, up: true }], "still held if Windows took nothing");
        assert_eq!((keys.on_desktop_switch(), keys.on_focus(true)), (vec![], vec![]));

        // Seen after all.
        keys.on_key(press(CAPS, false));
        keys.on_focus(false);
        keys.on_key(press(CAPS, true));
        assert!(!keys.blind);
    }

    #[test]
    fn ctrl_alt_del_is_never_touched() {
        let mut keys = remapper(&[(DELETE, 0)]);
        let secure = |up| Press { ctrl_alt: true, ..press(DELETE, up) };
        assert_eq!(keys.on_key(secure(false)), Answer::default());
        assert_eq!(keys.on_key(secure(true)), Answer::default());
        assert!(keys.on_key(press(DELETE, false)).swallow);
        // Held down first: what was pressed for it is let go, and the press passes.
        let mut keys = remapper(&[(DELETE, ESC)]);
        keys.on_key(press(DELETE, false));
        assert_eq!(keys.on_key(secure(false)), Answer { swallow: false, send: vec![Stroke { key: ESC, up: true }] });
    }

    #[test]
    fn altgr_brings_its_own_ctrl() {
        let ctrl = |up| Press { scan: ALTGR_CTRL_SCAN, ..press(LEFT_CTRL, up) };
        // Left Ctrl is remapped, AltGr isn't: AltGr must keep working.
        let mut keys = remapper(&[(LEFT_CTRL, ESC)]);
        assert_eq!((keys.on_key(ctrl(false)), keys.on_key(ctrl(true))), (Answer::default(), Answer::default()));
        // AltGr is remapped: no Ctrl may be left behind.
        let mut keys = remapper(&[(RIGHT_ALT, ESC)]);
        assert!(keys.on_key(ctrl(false)).swallow);
        assert_eq!(sent(&keys.on_key(press(RIGHT_ALT, false))), [(ESC, false)]);
        assert!(keys.on_key(ctrl(true)).swallow);
        assert_eq!(sent(&keys.on_key(press(RIGHT_ALT, true))), [(ESC, true)]);
        assert!(!keys.on_key(ctrl(true)).swallow);
    }

    #[test]
    fn everything_is_released_at_the_end() {
        let mut keys = remapper(&[(CAPS, LEFT_CTRL), (PAUSE, LEFT_CTRL), (DELETE, ESC), (0x70, 0)]);
        for key in [CAPS, PAUSE, DELETE, 0x70] {
            keys.on_key(press(key, false));
        }
        assert_eq!(keys.release_all(), [Stroke { key: ESC, up: true }, Stroke { key: LEFT_CTRL, up: true }]);
        assert_eq!(keys.release_all(), []);
    }

    #[test]
    fn rows_without_a_target_are_not_remaps() {
        let rows = KeyRemaps::new([KeyRemap { from: CAPS, to: CAPS }, KeyRemap { from: PAUSE, to: 0 }]);
        assert_eq!(map_of(&rows), Map::from([(PAUSE, 0)]));
        let mut hook = None;
        // No remap: no hook, and nothing to refuse.
        assert!(KeyHook::apply(&mut hook, &KeyRemaps::new([KeyRemap { from: CAPS, to: CAPS }])) && hook.is_none());
    }

    #[test]
    fn keys_carry_their_real_scan_codes() {
        let expected = [
            (CAPS, 0x3A, false),
            (ESC, 0x01, false),
            (LEFT_CTRL, 0x1D, false),
            (0xA3, 0x1D, true),
            (0x5B, 0x5B, true),
            (DELETE, 0x53, true),
            (PAUSE, 0x45, false),
            (0x70, 0x3B, false),
        ];
        for (key, scan, extended) in expected {
            assert_eq!(scan_code(key), (scan, extended), "{}", keys::name(key).unwrap());
        }
    }

    #[test]
    fn this_process_has_an_integrity_level() {
        let own = integrity_of(std::process::id()).unwrap();
        assert!(own >= 0x1000 && can_see(HWND::default(), own));
        assert_eq!(integrity_of(0), None);
    }
}

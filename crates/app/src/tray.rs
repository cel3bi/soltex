//! The notification-area icon and its menu, on a thread of its own. Its hidden window also hears about Windows' theme.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMessageW, HICON, HMENU, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_ENDSESSION, WM_NULL, WM_SETTINGCHANGE, WM_THEMECHANGED, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use crate::hub::{Event, Hub, lock};
use soltex_win::wide;

const CALLBACK: u32 = WM_APP + 1;
const MESSAGE: u32 = WM_APP + 2;
/// NIN_SELECT and NIN_KEYSELECT: a click, or Enter on the focused icon.
const SELECT: u32 = 0x400;
const KEY_SELECT: u32 = 0x401;

/// One line of the menu.
pub enum Item {
    Separator,
    /// Words only.
    Note(String),
    Action {
        text: String,
        checked: bool,
        run: Box<dyn Fn() + Send>,
    },
    Menu(String, Vec<Item>),
}

impl Item {
    pub fn action(text: impl Into<String>, run: impl Fn() + Send + 'static) -> Self {
        Self::Action { text: text.into(), checked: false, run: Box::new(run) }
    }
}

type Build = Box<dyn Fn() -> Vec<Item> + Send>;

struct Shared {
    hub: Arc<Hub>,
    build: Build,
    icon: HICON,
    created: u32,
    messages: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

thread_local! {
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

pub struct Tray {
    window: isize,
    messages: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    thread: Option<JoinHandle<()>>,
}

impl Tray {
    /// `build` makes the menu each time it opens, so it always shows how things are now.
    pub fn start(hub: Arc<Hub>, build: impl Fn() -> Vec<Item> + Send + 'static) -> Option<Self> {
        let (sender, receiver) = mpsc::channel();
        let messages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let queue = Arc::clone(&messages);
        let thread = std::thread::Builder::new().name("tray".to_owned()).spawn(move || run(hub, Box::new(build), queue, &sender)).ok()?;
        let window = receiver.recv().ok().flatten()?;
        Some(Self { window, messages, thread: Some(thread) })
    }

    /// A Windows notification.
    pub fn say(&self, title: &str, text: &str) {
        self.speaker()(title, text);
    }

    /// As [`Self::say`], from any thread and for as long as anyone likes: without the icon it does nothing.
    pub fn speaker(&self) -> impl Fn(&str, &str) + Send + Sync + 'static {
        let (window, messages) = (self.window, Arc::clone(&self.messages));
        move |title, text| {
            lock(&messages).push((title.to_owned(), text.to_owned()));
            post(window, MESSAGE);
        }
    }
}

fn post(window: isize, message: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(window as *mut _)), message, WPARAM(0), LPARAM(0));
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        post(self.window, WM_CLOSE);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(hub: Arc<Hub>, build: Build, messages: Arc<std::sync::Mutex<Vec<(String, String)>>>, ready: &mpsc::Sender<Option<isize>>) {
    unsafe {
        let instance = GetModuleHandleW(None).map(|module| HINSTANCE(module.0)).unwrap_or_default();
        let class = w!("SoltexTray");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: class, ..Default::default() });
        let size = (16 * GetDpiForSystem().max(96) as i32 + 48) / 96;
        // Resource 1 is the app's icon.
        #[allow(clippy::manual_dangling_ptr)]
        let icon = LoadImageW(Some(instance), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default();
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        SHARED.set(Some(Shared { hub, build, icon, created, messages }));
        // A hidden ordinary window, not a message-only one: only those hear theme changes and the taskbar restarting.
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            class,
            w!("Soltex"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        );
        let Ok(window) = window else {
            let _ = ready.send(None);
            return;
        };
        add(window, icon);
        let _ = ready.send(Some(window.0 as isize));
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if !icon.is_invalid() {
            let _ = DestroyIcon(icon);
        }
        SHARED.set(None);
    }
}

fn data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() }
}

fn copy(target: &mut [u16], text: &str) {
    let room = target.len() - 1;
    let mut length = 0;
    for (slot, unit) in target.iter_mut().zip(text.encode_utf16().take(room)) {
        *slot = unit;
        length += 1;
    }
    target[length] = 0;
}

fn add(window: HWND, icon: HICON) {
    let mut entry = data(window);
    entry.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    entry.uCallbackMessage = CALLBACK;
    entry.hIcon = icon;
    copy(&mut entry.szTip, "Soltex");
    unsafe {
        // At sign-in the taskbar may not be ready yet; TaskbarCreated adds the icon then.
        if Shell_NotifyIconW(NIM_ADD, &entry).as_bool() {
            entry.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &entry);
        }
    }
}

extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = std::panic::catch_unwind(|| handle(window, message, lparam)).unwrap_or(false);
    if handled { LRESULT(0) } else { unsafe { DefWindowProcW(window, message, wparam, lparam) } }
}

fn send(event: Event) {
    let hub = SHARED.with_borrow(|shared| shared.as_ref().map(|shared| Arc::clone(&shared.hub)));
    if let Some(hub) = hub {
        hub.send(event);
    }
}

fn handle(window: HWND, message: u32, lparam: LPARAM) -> bool {
    let created = SHARED.with_borrow(|shared| shared.as_ref().map(|shared| (shared.created, shared.icon)));
    match message {
        CALLBACK => match (lparam.0 & 0xFFFF) as u32 {
            SELECT | KEY_SELECT => {
                // The click gives this process the right to come to the front; use it before it passes.
                unsafe {
                    let _ = SetForegroundWindow(window);
                }
                send(Event::Show);
            }
            WM_CONTEXTMENU => menu(window),
            _ => {}
        },
        MESSAGE => {
            let waiting = SHARED.with_borrow(|shared| shared.as_ref().map(|shared| std::mem::take(&mut *lock(&shared.messages))));
            for (title, text) in waiting.into_iter().flatten() {
                let mut entry = data(window);
                entry.uFlags = NIF_INFO;
                entry.dwInfoFlags = NIIF_NONE;
                copy(&mut entry.szInfoTitle, &title);
                copy(&mut entry.szInfo, &text);
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &entry);
                }
            }
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            send(Event::SystemLook);
            return false;
        }
        WM_ENDSESSION => {
            send(Event::Quit(None));
            return false;
        }
        WM_CLOSE => unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(window));
            let _ = DestroyWindow(window);
        },
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        other if created.is_some_and(|(id, _)| id == other && id != 0) => {
            if let Some((_, icon)) = created {
                add(window, icon);
            }
        }
        _ => return false,
    }
    true
}

fn menu(window: HWND) {
    let Some(items) = SHARED.with_borrow(|shared| shared.as_ref().map(|shared| (shared.build)())) else { return };
    let mut actions = Vec::new();
    unsafe {
        let Ok(popup) = fill(&items, &mut actions) else { return };
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without the foreground the menu would stay open when clicked away from.
        let _ = SetForegroundWindow(window);
        let flags = TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY;
        let picked = TrackPopupMenuEx(popup, flags.0, at.x, at.y, window, None).0;
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(popup);
        if let Some(run) = usize::try_from(picked).ok().and_then(|picked| picked.checked_sub(1)).and_then(|index| actions.get(index)) {
            run();
        }
    }
}

unsafe fn fill<'a>(items: &'a [Item], actions: &mut Vec<&'a (dyn Fn() + Send)>) -> windows::core::Result<HMENU> {
    unsafe {
        let menu = CreatePopupMenu()?;
        for item in items {
            match item {
                Item::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None)?,
                Item::Note(text) => AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(wide(text).as_ptr()))?,
                Item::Action { text, checked, run } => {
                    actions.push(run.as_ref());
                    let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                    AppendMenuW(menu, flags, actions.len(), PCWSTR(wide(text).as_ptr()))?;
                }
                Item::Menu(text, children) => {
                    let child = fill(children, actions)?;
                    AppendMenuW(menu, MF_POPUP, child.0 as usize, PCWSTR(wide(text).as_ptr()))?;
                }
            }
        }
        Ok(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn menu_ids_reach_their_actions_through_submenus() {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let set = |value| move || LAST.store(value, Ordering::Relaxed);
        let items = [
            Item::Note("n".into()),
            Item::action("a", set(1)),
            Item::Menu("m".into(), vec![Item::action("b", set(2))]),
            Item::Separator,
            Item::action("c", set(3)),
        ];
        let mut actions = Vec::new();
        unsafe {
            let menu = fill(&items, &mut actions).unwrap();
            let _ = DestroyMenu(menu);
        }
        assert_eq!(actions.len(), 3);
        actions[1]();
        assert_eq!(LAST.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn long_text_is_cut_not_overrun() {
        let mut target = [9_u16; 8];
        copy(&mut target, "0123456789");
        assert_eq!(soltex_win::from_wide(&target), "0123456");
        copy(&mut target, "ab");
        assert_eq!(soltex_win::from_wide(&target), "ab");
    }
}

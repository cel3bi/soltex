//! The small label with an item's full path that shows when the pointer rests on it.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, NMHDR, NMTTDISPINFOW, TOOLTIPS_CLASSW, TTF_IDISHWND, TTM_ADDTOOLW,
    TTM_DELTOOLW, TTM_POP, TTM_RELAYEVENT, TTM_SETMAXTIPWIDTH, TTN_GETDISPINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, IsWindow, MSG, SendMessageW, WINDOW_STYLE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PWSTR, w};

use crate::desk::{self, instance};
use crate::screen::{class_name, text};

/// In place of words: ask for them when they are to be shown.
const ASK: *mut u16 = std::ptr::without_provenance_mut(usize::MAX);

struct Tip {
    window: HWND,
    /// The box it is for now.
    tool: HWND,
    /// What it shows; Windows reads it after the call that asked.
    words: Vec<u16>,
}

impl Drop for Tip {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
        }
    }
}

thread_local! {
    static TIP: RefCell<Option<Tip>> = const { RefCell::new(None) };
}

fn send(window: HWND, message: u32, lparam: isize) {
    unsafe { SendMessageW(window, message, Some(WPARAM(0)), Some(LPARAM(lparam))) };
}

fn tool(window: HWND) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_IDISHWND,
        hwnd: window,
        uId: window.0 as usize,
        lpszText: PWSTR(ASK),
        ..Default::default()
    }
}

fn make() -> Option<Tip> {
    unsafe {
        let classes = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES };
        let _ = InitCommonControlsEx(&classes);
        let style = WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX);
        let window = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, w!(""), style, 0, 0, 0, 0, None, None, Some(instance()), None).ok()?;
        // Long paths go on in a second line.
        send(window, TTM_SETMAXTIPWIDTH, 600);
        Some(Tip { window, tool: HWND::default(), words: Vec::new() })
    }
}

/// Lets the label follow the pointer over the boxes. The label itself is made when an item is first pointed at.
pub(crate) fn relay(message: &MSG) {
    if !matches!(message.message, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN) {
        return;
    }
    let over_item = desk::with(|desk| desk.tip(message.hwnd)).flatten().is_some();
    let window = TIP.with(|tip| {
        let mut tip = tip.borrow_mut();
        if tip.is_none() && over_item {
            *tip = make();
        }
        let tip = tip.as_mut()?;
        if over_item && tip.tool != message.hwnd {
            let (old, new) = (tool(tip.tool), tool(message.hwnd));
            if !tip.tool.is_invalid() {
                send(tip.window, TTM_DELTOOLW, &raw const old as isize);
            }
            send(tip.window, TTM_ADDTOOLW, &raw const new as isize);
            tip.tool = message.hwnd;
        }
        Some(tip.window)
    });
    // It asks for its words during the call, so nothing may be borrowed.
    if let Some(window) = window {
        send(window, TTM_RELAYEVENT, message as *const MSG as isize);
    }
}

/// Takes the label away, such as when another item is under the pointer.
pub(crate) fn hide() {
    let window = TIP.try_with(|tip| tip.try_borrow().ok()?.as_ref().map(|tip| tip.window)).ok().flatten();
    if let Some(window) = window.filter(|window| unsafe { IsWindow(Some(*window)) }.as_bool()) {
        send(window, TTM_POP, 0);
    }
}

/// Lets go of the label before the thread ends.
pub(crate) fn end() {
    let tip = TIP.take();
    drop(tip);
}

/// Answers the label asking for its words.
pub(crate) fn notified(window: HWND, lparam: LPARAM) -> Option<LRESULT> {
    // SAFETY: the parameter of every WM_NOTIFY is an NMHDR, and that of this one an NMTTDISPINFOW.
    let header = unsafe { &*(lparam.0 as *const NMHDR) };
    if header.code != TTN_GETDISPINFOW || class_name(header.hwndFrom) != "tooltips_class32" {
        return None;
    }
    let words = desk::with(|desk| desk.tip(window)).flatten().unwrap_or_default();
    TIP.with(|tip| {
        let mut tip = tip.try_borrow_mut().ok()?;
        let tip = tip.as_mut()?;
        tip.words = text(&words);
        let info = unsafe { &mut *(lparam.0 as *mut NMTTDISPINFOW) };
        info.lpszText = PWSTR(tip.words.as_mut_ptr());
        Some(LRESULT(0))
    })
}

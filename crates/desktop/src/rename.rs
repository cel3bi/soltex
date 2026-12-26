//! The field that takes a group's new name, right over its header.

use soltex_win::from_wide;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject, FW_SEMIBOLD, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::UI::Controls::{EM_LIMITTEXT, EM_SETMARGINS, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VIRTUAL_KEY, VK_ESCAPE, VK_RETURN, VK_TAB};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EC_LEFTMARGIN, EC_RIGHTMARGIN, ES_AUTOHSCROLL, GW_OWNER, GetWindow, GetWindowTextW, SW_SHOW,
    SendMessageW, SetForegroundWindow, ShowWindow, WINDOW_STYLE, WM_CHAR, WM_KEYDOWN, WM_KILLFOCUS, WM_NCDESTROY, WM_SETFONT, WS_BORDER,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::desk::{self, instance};
use crate::layout::Pixels;
use crate::model::MAXIMUM_TITLE;
use crate::screen::text;

/// Opens the field. Enter or a click elsewhere takes the name, Escape doesn't.
pub(crate) fn open(owner: HWND, id: usize, title: &str, rect: Pixels, scale: f64) {
    unsafe {
        let (style, words) = (WS_POPUP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32), text(title));
        let Ok(field) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("EDIT"),
            PCWSTR(words.as_ptr()),
            style,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            Some(owner),
            None,
            Some(instance()),
            None,
        ) else {
            return;
        };
        let height = -(13.0 * scale).round() as i32;
        let font = CreateFontW(
            height,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let send = |message: u32, wparam: usize, lparam: isize| SendMessageW(field, message, Some(WPARAM(wparam)), Some(LPARAM(lparam)));
        send(WM_SETFONT, font.0 as usize, 0);
        send(EM_LIMITTEXT, MAXIMUM_TITLE, 0);
        let margin = (5.0 * scale).round() as isize;
        send(EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, margin | margin << 16);
        send(EM_SETSEL, 0, -1);
        if !SetWindowSubclass(field, Some(procedure), id, font.0 as usize).as_bool() {
            let _ = DestroyWindow(field);
            let _ = DeleteObject(font.into());
            return;
        }
        let _ = ShowWindow(field, SW_SHOW);
        let _ = SetForegroundWindow(field);
        let _ = SetFocus(Some(field));
    }
}

/// Closes the field and, for `true`, gives the group its name. Back to the group with the keyboard after a key.
fn close(field: HWND, id: usize, take: bool, back: bool) {
    let title = unsafe {
        let mut buffer = [0_u16; MAXIMUM_TITLE + 1];
        let length = GetWindowTextW(field, &mut buffer);
        from_wide(&buffer[..length.max(0) as usize])
    };
    unsafe {
        let owner = GetWindow(field, GW_OWNER);
        // Closing takes the keyboard away, which must not end up here again; what is left is letting go of the font.
        let _ = SetWindowSubclass(field, Some(procedure), id, 0);
        if back && let Ok(owner) = owner {
            let _ = SetFocus(Some(owner));
        }
        let _ = DestroyWindow(field);
    }
    if take {
        desk::act(|desk| desk.renamed(id, &title));
    }
}

unsafe extern "system" fn procedure(field: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, id: usize, font: usize) -> LRESULT {
    let handled = std::panic::catch_unwind(|| match (message, VIRTUAL_KEY(wparam.0 as u16)) {
        (WM_KEYDOWN, VK_RETURN) => {
            close(field, id, true, true);
            true
        }
        (WM_KEYDOWN, VK_ESCAPE) => {
            close(field, id, false, true);
            true
        }
        // They would only beep.
        (WM_CHAR, VK_RETURN | VK_ESCAPE | VK_TAB) => true,
        (WM_KILLFOCUS, _) if font != 0 => {
            close(field, id, true, false);
            true
        }
        _ => false,
    });
    if handled.unwrap_or(false) {
        return LRESULT(0);
    }
    unsafe {
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(field, Some(procedure), id);
            if font != 0 {
                let _ = DeleteObject(HFONT(font as *mut _).into());
            }
        }
        DefSubclassProc(field, message, wparam, lparam)
    }
}

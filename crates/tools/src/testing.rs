//! What the tests share: nothing here touches the person's desktop, settings or input.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use soltex_win::registry::{Hive, delete_tree};
use soltex_win::wide;
use windows::Win32::Foundation::{GENERIC_ALL, HWND};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, SetThreadDesktop};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, ShowWindow, WINDOW_EX_STYLE, WS_CAPTION, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU,
};
use windows::core::{PCWSTR, w};

fn unique() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A folder of its own, removed afterwards.
pub struct TempFolder(PathBuf);

impl TempFolder {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("soltex-tools-{}", unique()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        let path = self.join(name);
        std::fs::write(&path, "x").unwrap();
        path
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A key of its own under `HKCU\Software\SoltexTests`, removed afterwards.
pub struct RegistrySandbox(pub String);

impl RegistrySandbox {
    pub fn new() -> Self {
        Self(format!(r"Software\SoltexTests\{}-tools", unique()))
    }

    pub fn key(&self, name: &str) -> String {
        format!(r"{}\{name}", self.0)
    }
}

impl Drop for RegistrySandbox {
    fn drop(&mut self) {
        let _ = delete_tree(Hive::CurrentUser, &self.0);
    }
}

/// Runs `test` on a thread whose windows are on a desktop nobody sees.
pub fn on_hidden_desktop(test: impl FnOnce() + Send + 'static) {
    let run = move || unsafe {
        let name = wide(format!("SoltexTools{}", unique()));
        let desktop = CreateDesktopW(PCWSTR(name.as_ptr()), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None).unwrap();
        SetThreadDesktop(desktop).unwrap();
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
        let _ = CloseDesktop(desktop); // gone once this thread ends
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    };
    if let Err(panic) = std::thread::spawn(run).join() {
        std::panic::resume_unwind(panic);
    }
}

pub struct TestWindow(pub HWND);

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// A plain window, sizable or like a dialog. Only for [`on_hidden_desktop`].
pub fn window(sizable: bool) -> TestWindow {
    let style = if sizable { WS_OVERLAPPEDWINDOW } else { WS_POPUP | WS_CAPTION | WS_SYSMENU };
    unsafe {
        let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("Static"), w!("Test"), style, 5, 5, 300, 200, None, None, None, None).unwrap();
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        TestWindow(window)
    }
}

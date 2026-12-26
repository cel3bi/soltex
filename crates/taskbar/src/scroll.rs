//! Scrolling over the taskbar changes the volume. A low-level mouse hook on a thread of its own, so the pointer never
//! waits for the app, turns each wheel notch over a taskbar into a call of the app's volume callback.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetMessageW, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_MOUSE_LL, WM_MOUSEWHEEL, WM_QUIT, WindowFromPoint,
};
use windows::core::PCWSTR;

use crate::probe::class_name;

/// Changes the volume by that many notches of the wheel, up when positive.
pub type VolumeCallback = Arc<dyn Fn(i32) + Send + Sync>;

const NOTCH: i32 = 120;
const MOST: i32 = 10;

/// Wheel movement over the taskbar not yet turned into a volume change.
#[derive(Default)]
struct Wheel {
    remainder: i32,
}

impl Wheel {
    /// The whole notches now reached, at most ten; the part of one left over is kept. High-resolution wheels and
    /// touchpads report a notch as several smaller deltas, which add up to one. Turning the other way starts over.
    fn turn(&mut self, delta: i32) -> i32 {
        if delta == 0 {
            return 0;
        }
        if self.remainder.signum() == -delta.signum() {
            self.remainder = 0;
        }
        self.remainder += delta;
        let notches = (self.remainder / NOTCH).clamp(-MOST, MOST);
        self.remainder %= NOTCH; // movement past the cap is dropped, not saved for later
        notches
    }
}

struct Hooked {
    wheel: Wheel,
    volume: mpsc::Sender<i32>,
}

thread_local! {
    static HOOKED: RefCell<Option<Hooked>> = const { RefCell::new(None) };
}

/// The running hook. Dropping it stops everything.
pub(crate) struct ScrollVolume {
    hook: Option<JoinHandle<()>>,
    volume: Option<JoinHandle<()>>,
    thread: u32,
}

impl ScrollVolume {
    /// `None` when Windows refused the hook.
    pub fn start(change: VolumeCallback) -> Option<Self> {
        let (send, receive) = mpsc::channel();
        // Apart from the hook, which must answer Windows quickly.
        let volume = std::thread::Builder::new().name("Taskbar volume".into()).spawn(move || forward(&receive, &change)).ok()?;
        let (ready, started) = mpsc::channel();
        let hook = std::thread::Builder::new().name("Taskbar wheel".into()).spawn(move || run(send, &ready)).ok()?;
        let thread = started.recv_timeout(Duration::from_secs(5)).unwrap_or(0);
        if thread == 0 {
            return None;
        }
        Some(Self { hook: Some(hook), volume: Some(volume), thread })
    }
}

impl Drop for ScrollVolume {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        for thread in [self.hook.take(), self.volume.take()].into_iter().flatten() {
            let _ = thread.join();
        }
    }
}

/// Passes the notches on, those that came in during a slow change as one.
fn forward(notches: &mpsc::Receiver<i32>, change: &VolumeCallback) {
    while let Ok(first) = notches.recv() {
        let total: i32 = first + notches.try_iter().sum::<i32>();
        if total != 0 {
            let _ = catch_unwind(AssertUnwindSafe(|| change(total)));
        }
    }
}

fn run(volume: mpsc::Sender<i32>, ready: &mpsc::Sender<u32>) {
    unsafe {
        HOOKED.set(Some(Hooked { wheel: Wheel::default(), volume }));
        let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(module.into()), 0);
        if let Ok(hook) = hook {
            let _ = ready.send(GetCurrentThreadId());
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {}
            let _ = UnhookWindowsHookEx(hook);
        } else {
            let _ = ready.send(0);
        }
        HOOKED.set(None);
    }
}

unsafe extern "system" fn on_mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && message.0 as u32 == WM_MOUSEWHEEL {
        // SAFETY: Windows passes this structure with every low-level mouse message.
        let mouse = unsafe { &*(data.0 as *const MSLLHOOKSTRUCT) };
        let ours = catch_unwind(|| wheel(mouse.pt, i32::from((mouse.mouseData >> 16) as u16 as i16))).unwrap_or(false);
        if ours {
            return LRESULT(1); // the wheel goes no further
        }
    }
    unsafe { CallNextHookEx(None, code, message, data) }
}

/// Whether the wheel turned over a taskbar.
fn wheel(at: POINT, delta: i32) -> bool {
    HOOKED.with(|hooked| {
        let Ok(mut hooked) = hooked.try_borrow_mut() else { return false };
        let Some(hooked) = hooked.as_mut() else { return false };
        if !over_taskbar(at) {
            hooked.wheel = Wheel::default(); // part of a notch from earlier does not carry over
            return false;
        }
        let notches = hooked.wheel.turn(delta);
        notches == 0 || hooked.volume.send(notches).is_ok()
    })
}

fn over_taskbar(at: POINT) -> bool {
    let root = unsafe { GetAncestor(WindowFromPoint(at), GA_ROOT) };
    !root.is_invalid() && matches!(class_name(root).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn deltas_add_up_to_notches() {
        let mut wheel = Wheel::default();
        assert_eq!((wheel.turn(120), wheel.turn(-240), wheel.turn(0)), (1, -2, 0));
        // A touchpad's small steps make one notch.
        assert_eq!([30, 30, 30, 30, 30].map(|delta| wheel.turn(delta)), [0, 0, 0, 1, 0]);
        // Turning back starts over.
        assert_eq!((wheel.turn(-100), wheel.turn(-20)), (0, -1));
        assert_eq!(wheel.remainder, 0);
        // Past the cap the rest is dropped.
        assert_eq!((wheel.turn(120 * 30 + 60), wheel.remainder), (10, 60));
        assert_eq!(wheel.turn(60), 1);
    }

    #[test]
    fn notches_reach_the_callback() {
        let total = Arc::new(Mutex::new(0));
        let sum = total.clone();
        let (send, receive) = mpsc::channel();
        for notches in [1, 2, -4, 1, 5] {
            send.send(notches).unwrap();
        }
        drop(send);
        forward(&receive, &(Arc::new(move |notches| *sum.lock().unwrap() += notches) as VolumeCallback));
        assert_eq!(*total.lock().unwrap(), 5);
        assert!(!over_taskbar(POINT { x: -30_000, y: -30_000 }));
    }
}

//! Ctrl + Alt + 1 and 2, from any app, while the person wants them.

use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT};

const FIRST: i32 = 8101;

/// Both shortcuts, until it is dropped.
pub struct Favorites {
    thread: u32,
    worker: Option<JoinHandle<()>>,
}

impl Favorites {
    /// `press` gets 0 or 1, on a thread of its own. The numbers another program already uses come back as the second value.
    pub fn start(press: impl Fn(usize) + Send + 'static) -> Option<(Self, Vec<usize>)> {
        let (sender, receiver) = mpsc::channel();
        let run = move || unsafe {
            // Messages can only be posted to a thread that has a queue.
            let mut message = MSG::default();
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            let keys = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
            let taken = (0..2).filter(|index| RegisterHotKey(None, FIRST + index, keys, u32::from(b'1') + *index as u32).is_err());
            let taken: Vec<usize> = taken.map(|index| index as usize).collect();
            let _ = sender.send((GetCurrentThreadId(), taken));
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                if message.message == WM_HOTKEY {
                    press((message.wParam.0 as i32 - FIRST).clamp(0, 1) as usize);
                }
            }
            for index in 0..2 {
                let _ = UnregisterHotKey(None, FIRST + index);
            }
        };
        let worker = std::thread::Builder::new().name("audio shortcuts".to_owned()).spawn(run).ok()?;
        let (thread, taken) = receiver.recv().ok()?;
        Some((Self { thread, worker: Some(worker) }, taken))
    }
}

impl Drop for Favorites {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

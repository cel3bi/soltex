//! Messages from the tray, later launches and background work to the thread that owns the window.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
};

use crate::settings::Destination;

pub enum Event {
    /// Bring the window to the front, opening it if needed.
    Show,
    Go(Destination, Option<String>),
    /// Quit. The sender, when there is one, learns whether that went ahead.
    Quit(Option<Sender<bool>>),
    /// Windows changed its theme, contrast or animation setting.
    SystemLook,
    /// Background state changed; draw again.
    Refresh,
}

pub struct Hub {
    queue: Mutex<VecDeque<Event>>,
    window: Mutex<Option<egui::Context>>,
    signal: HANDLE,
}

// The event handle may be used from any thread.
unsafe impl Send for Hub {}
unsafe impl Sync for Hub {}

impl Hub {
    pub fn new() -> windows::core::Result<Self> {
        let signal = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Self { queue: Mutex::default(), window: Mutex::default(), signal })
    }

    pub fn send(&self, event: Event) {
        if !matches!(event, Event::Refresh) {
            lock(&self.queue).push_back(event);
            unsafe {
                let _ = SetEvent(self.signal);
            }
        }
        if let Some(window) = lock(&self.window).as_ref() {
            window.request_repaint();
        }
    }

    pub fn take(&self) -> Option<Event> {
        lock(&self.queue).pop_front()
    }

    /// The open window, so events can wake it.
    pub fn attach(&self, window: Option<egui::Context>) {
        *lock(&self.window) = window;
    }

    /// Waits for the next event while no window is open. Window messages are still handled: the hidden windows
    /// this thread owns would otherwise hold up every broadcast in the session.
    pub fn wait(&self) -> Event {
        loop {
            if let Some(event) = self.take() {
                return event;
            }
            unsafe {
                MsgWaitForMultipleObjectsEx(Some(&[self.signal]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.signal);
        }
    }
}

/// Locks, even after another thread panicked while holding it: the data here is always whole.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long the window waits before drawing again when nothing asks it to.
pub const IDLE: Duration = Duration::from_secs(3600);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn events_arrive_in_order_from_other_threads() {
        let hub = Arc::new(Hub::new().unwrap());
        let sender = Arc::clone(&hub);
        let thread = std::thread::spawn(move || {
            sender.send(Event::Show);
            sender.send(Event::Refresh);
            std::thread::sleep(Duration::from_millis(30));
            sender.send(Event::Go(Destination::Audio, None));
        });
        assert!(matches!(hub.wait(), Event::Show));
        assert!(matches!(hub.wait(), Event::Go(Destination::Audio, None)));
        assert!(hub.take().is_none());
        thread.join().unwrap();
    }
}

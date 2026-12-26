//! The helper's own thread: it asks XAML for the visual tree, waits for the app's signals, and starts the passes.
//! XAML is asked from here because the call waits for the XAML threads.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    CreateEventW, GetProcessTimes, INFINITE, OpenEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{SMTO_BLOCK, SendMessageTimeoutW};
use windows::core::{Owned, PCWSTR};
use windows_core::{IUnknown, Interface};

use soltex_win::wide;

use crate::abi::{IVisualTreeService3, IXamlDiagnostics};
use crate::change::{Code, Result, code};
use crate::guard::{given_up, guarded};
use crate::log::log;
use crate::settings::{self, Owner, Rules};
use crate::{attach, com, config, pass};

/// A burst of changes in the tree makes one pass.
const SETTLE: Duration = Duration::from_millis(30);

static STARTED: AtomicBool = AtomicBool::new(false);
/// Set when the tree has something new. Kept for as long as the process lives.
static WAKE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

pub fn wake() {
    let event = HANDLE(WAKE.load(Ordering::Acquire));
    if !event.is_invalid() {
        unsafe {
            let _ = SetEvent(event);
        }
    }
}

/// Starts the helper with Windows' access to the XAML of this process. Once; another try after it failed is fine.
pub fn start(site: &IUnknown) -> Result<()> {
    if STARTED.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let result = begin(site);
    if result.is_err() {
        STARTED.store(false, Ordering::Release);
        attach::allow_again();
    }
    result
}

fn begin(site: &IUnknown) -> Result<()> {
    let error = |error: windows_core::Error| error.code();
    let diagnostics: IXamlDiagnostics = site.cast().map_err(error)?;
    let service: IVisualTreeService3 = site.cast().map_err(error)?;
    let config = config::current();
    let name = wide(format!("{}.{}", config.event, std::process::id()));
    unsafe {
        if let Ok(existing) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) {
            let _ = CloseHandle(existing);
            log!("another copy of this helper already serves this process");
            return Ok(());
        }
        if WAKE.load(Ordering::Acquire).is_null() {
            WAKE.store(CreateEventW(None, false, false, None).map_err(error)?.0, Ordering::Release);
        }
        com::set_diagnostics(diagnostics);
        // Signalled from the start, so that the settings are applied once the tree is known. That it exists tells the app
        // that the helper is at work.
        let signal = Event(Owned::new(CreateEventW(None, false, true, PCWSTR(name.as_ptr())).map_err(error)?));
        log!("helper started in process {} (key={})", std::process::id(), config.key);
        let service = Service(service);
        std::thread::Builder::new()
            .name("Soltex taskbar".into())
            .spawn(move || guarded((), || run(service, signal)))
            .map_err(|error| windows_core::Error::from(error).code())?;
    }
    Ok(())
}

struct Event(Owned<HANDLE>);
// SAFETY: a handle belongs to the whole process.
unsafe impl Send for Event {}

struct Service(IVisualTreeService3);
// SAFETY: made to be called from a thread of the debugger, not the XAML threads.
unsafe impl Send for Service {}

struct Worker {
    service: Service,
    signal: Event,
    /// The rules in place.
    rules: Vec<String>,
    /// The app named in the settings, and its process while that is waited for.
    owner: Owner,
    owner_process: Option<Owned<HANDLE>>,
}

fn run(service: Service, signal: Event) {
    let rules = Rules::read_lines();
    let parsed = Rules::parse(&rules);
    pass::lock().book.set_rules(parsed);
    let mut worker = Worker { service, signal, rules, owner: Owner::default(), owner_process: None };
    let result = worker.walk(false);
    if let Err(error) = result {
        settings::write_failure(error.0);
        // The app may try again: without the event the helper counts as not loaded.
        drop(worker);
        STARTED.store(false, Ordering::Release);
        attach::allow_again();
        return;
    }
    while !given_up() && guarded(true, || worker.step()) {}
    log!("the helper stopped");
}

impl Worker {
    /// Waits for something to do and does it. `false` ends the helper.
    fn step(&mut self) -> bool {
        let mut waits = vec![*self.signal.0, HANDLE(WAKE.load(Ordering::Acquire))];
        waits.extend(self.owner_process.as_ref().map(|process| **process));
        let woken = unsafe { WaitForMultipleObjects(&waits, false, INFINITE) }.0.wrapping_sub(WAIT_OBJECT_0.0);
        match woken {
            2 => {
                // The app quit or crashed: a look meant only while it watches must not stay.
                self.owner_process = None;
                owner_gone(self.owner, "has ended");
                pass::start_everywhere();
                return true;
            }
            0 | 1 => {}
            _ => return false,
        }
        std::thread::sleep(SETTLE);
        if woken == 0 {
            let request = settings::request();
            let rules = Rules::read_lines();
            if rules != self.rules {
                self.replace_rules(rules);
            }
            pass::lock().request = request;
        }
        self.watch_owner();
        pass::start_everywhere();
        true
    }

    /// Has XAML report the whole tree, and every change of it from then on.
    fn walk(&self, again: bool) -> Result<()> {
        pass::lock().book.start_walk();
        let mut result = Ok(());
        for pause in [100, 400, 0] {
            unsafe {
                if again {
                    let _ = self.service.0.UnadviseVisualTreeChange(com::watcher());
                }
                result = self.service.0.AdviseVisualTreeChange(com::watcher()).ok_code();
            }
            if result.is_ok() || !again {
                break;
            }
            std::thread::sleep(Duration::from_millis(pause));
        }
        let unused = pass::lock().book.finish_walk(code(&result));
        drop(unused);
        let counts = pass::lock().book.counts();
        log!("walked the tree hr=0x{:08X} targets={} styled={}", code(&result), counts.targets, counts.styled);
        result
    }

    /// Undoes what the old rules changed, then walks the tree for the new ones.
    fn replace_rules(&mut self, lines: Vec<String>) {
        let rules = Rules::parse(&lines);
        let count = rules.list.len();
        pass::lock().book.clear_rules();
        for window in pass::windows() {
            unsafe {
                SendMessageTimeoutW(HWND(window as *mut _), pass::UNDO_STYLES, WPARAM(0), LPARAM(0), SMTO_BLOCK, 5000, None);
            }
        }
        let owed = pass::lock().book.set_rules(rules);
        if owed > 0 {
            log!("{owed} style(s) are still to be restored on their thread");
        }
        self.rules = lines;
        let _ = self.walk(true);
        log!("rules replaced: {count} rule(s)");
    }

    /// Waits for the app the settings name, if that changed. One that no longer runs, or whose number now belongs to a
    /// program started at another time, has already ended. One that cannot be opened is not watched.
    fn watch_owner(&mut self) {
        let owner = settings::owner();
        if owner == self.owner {
            return;
        }
        self.owner = owner;
        self.owner_process = None;
        if owner.process == 0 {
            return;
        }
        unsafe {
            let process = match OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, owner.process) {
                Ok(process) => Owned::new(process),
                Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return owner_gone(owner, "is not running"),
                Err(error) => return log!("the app (process {}) cannot be watched: {error}", owner.process),
            };
            let (mut created, mut exit, mut kernel, mut user) = Default::default();
            let known = GetProcessTimes(*process, &mut created, &mut exit, &mut kernel, &mut user).is_ok();
            let FILETIME { dwLowDateTime: low, dwHighDateTime: high } = created;
            if owner.start != 0 && known && u64::from(high) << 32 | u64::from(low) != owner.start {
                return owner_gone(owner, "is not running (its number belongs to another program)");
            }
            if WaitForSingleObject(*process, 0) == WAIT_OBJECT_0 {
                return owner_gone(owner, "has ended");
            }
            self.owner_process = Some(process);
        }
    }
}

fn owner_gone(owner: Owner, why: &str) {
    pass::lock().gone = Some(owner);
    log!("the app (process {}) {why}: the resting look applies", owner.process);
}

//! The helper as a Windows service: running, installing and removing it, straight through the Service Control Manager.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use soltex_cooling::{Event, SERVICE_NAME};
use soltex_win::wide;
use windows::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_EXISTS, ERROR_SERVICE_MARKED_FOR_DELETE, ERROR_SERVICE_NOT_ACTIVE, NO_ERROR, WIN32_ERROR,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

const DISPLAY_NAME: &str = "Soltex cooling helper";
const DESCRIPTION: &str = "Drives the motherboard fan headers from the processor temperature for Soltex. When it stops, the BIOS controls \
     the fans again.";

/// Tells the service's work that something changed.
#[derive(Clone)]
pub struct Signal {
    wake: Event,
    stopping: &'static AtomicBool,
}

impl Signal {
    pub fn new(stopping: &'static AtomicBool) -> io::Result<Self> {
        Ok(Self { wake: Event::new()?, stopping })
    }

    /// Ends the current `wait` early.
    pub fn wake(&self) {
        self.wake.set();
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.wake.set();
    }

    /// Waits for `time` or until it is woken. False once the work has to stop.
    pub fn wait(&self, time: Duration) -> bool {
        self.wake.wait(time);
        self.wake.reset();
        !self.stopping.load(Ordering::SeqCst)
    }
}

// ---- running as the service ----

type Work = fn(&Signal);

struct Running {
    work: Work,
    signal: Signal,
}

static RUNNING: OnceLock<Running> = OnceLock::new();
static STOPPING: AtomicBool = AtomicBool::new(false);
static STATUS: AtomicIsize = AtomicIsize::new(0);
static PROGRESS: AtomicU32 = AtomicU32::new(0);

/// Runs `work` as the service, until Windows stops it. Fails when the helper wasn't started by Windows as a service.
pub fn run(work: Work) -> Result<(), String> {
    let signal = Signal::new(&STOPPING).map_err(|error| error.to_string())?;
    let _ = RUNNING.set(Running { work, signal });
    let mut name = wide(SERVICE_NAME);
    let table =
        [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(main) }, SERVICE_TABLE_ENTRYW::default()];
    // SAFETY: the table and the name outlive the call, which returns when the service has stopped.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.map_err(|_| "Only Windows can start the helper as a service.".into())
}

unsafe extern "system" fn main(_: u32, _: *mut PWSTR) {
    let Some(running) = RUNNING.get() else { return };
    let name = wide(SERVICE_NAME);
    // SAFETY: the name outlives the call; the handler uses only statics.
    let Ok(status) = (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(control), None) }) else { return };
    STATUS.store(status.0 as isize, Ordering::SeqCst);
    report(SERVICE_START_PENDING, 0, 5000);
    report(SERVICE_RUNNING, SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN, 0);
    if catch_unwind(AssertUnwindSafe(|| (running.work)(&running.signal))).is_err() {
        // The headers went back while the panic passed. Ending without a word makes Windows start the helper again.
        std::process::exit(1);
    }
    report(SERVICE_STOPPED, 0, 0);
}

unsafe extern "system" fn control(control: u32, _: u32, _: *mut std::ffi::c_void, _: *mut std::ffi::c_void) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, 0, 15000);
            if let Some(running) = RUNNING.get() {
                running.signal.stop();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

fn report(state: SERVICE_STATUS_CURRENT_STATE, accepted: u32, wait: u32) {
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwCheckPoint: if pending { PROGRESS.fetch_add(1, Ordering::SeqCst) + 1 } else { 0 },
        dwWaitHint: wait,
        ..Default::default()
    };
    // SAFETY: the handle came from Windows and stays valid until the process ends.
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(STATUS.load(Ordering::SeqCst) as *mut _), &status);
    }
}

// ---- installing and removing ----

/// What installing needs from the Service Control Manager. Problems are sentences for the user.
pub trait Services {
    fn exists(&self) -> Result<bool, String>;
    /// Registers the service, or points the existing one at `command`. It starts with Windows and again after a failure.
    fn register(&self, command: &str) -> Result<(), String>;
    /// Starts it and waits until it runs.
    fn start(&self) -> Result<(), String>;
    /// Stops it and waits: it gives the headers back to the BIOS as it stops.
    fn stop(&self) -> Result<(), String>;
    /// Removes the registration; a running service goes once it stops.
    fn delete(&self) -> Result<(), String>;
}

pub struct ServiceManager;

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the handle.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn is(error: &windows::core::Error, code: WIN32_ERROR) -> bool {
    error.code() == code.to_hresult()
}

fn manager() -> Result<Handle, String> {
    // SAFETY: a plain call.
    let manager = unsafe { OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) };
    manager.map(Handle).map_err(|_| "The Service Control Manager could not be opened.".into())
}

/// `None` when the service isn't registered.
fn open(manager: &Handle, access: u32) -> Result<Option<Handle>, String> {
    let name = wide(SERVICE_NAME);
    // SAFETY: the name outlives the call.
    match unsafe { OpenServiceW(manager.0, PCWSTR(name.as_ptr()), access) } {
        Ok(service) => Ok(Some(Handle(service))),
        Err(error) if is(&error, ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
        Err(_) => Err("The cooling helper service could not be opened.".into()),
    }
}

fn wait_for(service: &Handle, state: SERVICE_STATUS_CURRENT_STATE, time: Duration) -> Result<(), String> {
    let until = Instant::now() + time;
    let mut status = SERVICE_STATUS::default();
    while Instant::now() < until {
        // SAFETY: the status outlives the call.
        if unsafe { QueryServiceStatus(service.0, &mut status) }.is_err() || status.dwCurrentState == state {
            return Ok(());
        }
        // One that ends right after it was started won't run later.
        if state == SERVICE_RUNNING && status.dwCurrentState == SERVICE_STOPPED {
            return Err("The cooling helper service did not start.".into());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(format!("The cooling helper service did not {} in time.", if state == SERVICE_RUNNING { "start" } else { "stop" }))
}

impl Services for ServiceManager {
    fn exists(&self) -> Result<bool, String> {
        Ok(open(&manager()?, SERVICE_QUERY_STATUS)?.is_some())
    }

    fn register(&self, command: &str) -> Result<(), String> {
        let manager = manager()?;
        let (name, display, command) = (wide(SERVICE_NAME), wide(DISPLAY_NAME), wide(command));
        let (name, display, command) = (PCWSTR(name.as_ptr()), PCWSTR(display.as_ptr()), PCWSTR(command.as_ptr()));
        let (kind, start, errors) = (SERVICE_WIN32_OWN_PROCESS, SERVICE_AUTO_START, SERVICE_ERROR_NORMAL);
        // SAFETY: every string outlives the calls that use it, and Windows copies the two structures.
        unsafe {
            let made =
                CreateServiceW(manager.0, name, display, SERVICE_ALL_ACCESS, kind, start, errors, command, None, None, None, None, None);
            let service = match made {
                Ok(service) => Handle(service),
                Err(error) if is(&error, ERROR_SERVICE_EXISTS) => {
                    let service = open(&manager, SERVICE_ALL_ACCESS)?.ok_or("The cooling helper service could not be opened.")?;
                    ChangeServiceConfigW(service.0, kind, start, errors, command, None, None, None, None, None, display)
                        .map_err(|_| "The cooling helper service could not be updated.")?;
                    service
                }
                Err(_) => return Err("The cooling helper service could not be registered.".into()),
            };
            let mut text = wide(DESCRIPTION);
            let description = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
            let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some((&raw const description).cast()));
            // Again after 5 seconds, three times; the count starts over after a day.
            let mut actions = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 }; 3];
            let failure = SERVICE_FAILURE_ACTIONSW {
                dwResetPeriod: 86400,
                cActions: actions.len() as u32,
                lpsaActions: actions.as_mut_ptr(),
                ..Default::default()
            };
            let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some((&raw const failure).cast()));
        }
        Ok(())
    }

    fn start(&self) -> Result<(), String> {
        let service = open(&manager()?, SERVICE_ALL_ACCESS)?.ok_or("The cooling helper service could not be opened.")?;
        // SAFETY: a plain call.
        match unsafe { StartServiceW(service.0, None) } {
            Err(error) if !is(&error, ERROR_SERVICE_ALREADY_RUNNING) => Err("The cooling helper service did not start.".into()),
            _ => wait_for(&service, SERVICE_RUNNING, Duration::from_secs(20)),
        }
    }

    fn stop(&self) -> Result<(), String> {
        let Some(service) = open(&manager()?, SERVICE_ALL_ACCESS)? else { return Ok(()) };
        let mut status = SERVICE_STATUS::default();
        // SAFETY: the status outlives the call.
        match unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } {
            Err(error) if is(&error, ERROR_SERVICE_NOT_ACTIVE) => Ok(()),
            // It is stopping already.
            Err(error) if !is(&error, ERROR_SERVICE_CANNOT_ACCEPT_CTRL) => Err("The cooling helper service did not stop.".into()),
            _ => wait_for(&service, SERVICE_STOPPED, Duration::from_secs(30)),
        }
    }

    fn delete(&self) -> Result<(), String> {
        const DELETE: u32 = 0x10000;
        let service = open(&manager()?, DELETE).map_err(|_| "The cooling helper service could not be opened for removal.")?;
        let Some(service) = service else { return Ok(()) };
        // SAFETY: a plain call.
        match unsafe { DeleteService(service.0) } {
            Err(error) if !is(&error, ERROR_SERVICE_MARKED_FOR_DELETE) => Err("The cooling helper service could not be removed.".into()),
            _ => Ok(()),
        }
    }
}

/// `"<executable>" --service`, quoted so a space in the path can't name another program.
pub fn command(executable: &std::path::Path) -> Result<String, String> {
    let path = executable.to_str().filter(|_| executable.as_os_str().encode_wide().all(|unit| unit != u16::from(b'"')));
    path.map(|path| format!("\"{path}\" --service")).ok_or_else(|| "The helper's folder has a name it can't use.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_wakes_and_stops_the_work() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let signal = Signal::new(&STOP).unwrap();
        assert!(signal.wait(Duration::ZERO));
        signal.wake();
        let started = Instant::now();
        assert!(signal.wait(Duration::from_secs(20)));
        assert!(started.elapsed() < Duration::from_secs(10));
        let other = signal.clone();
        let stopper = std::thread::spawn(move || other.stop());
        assert!(!signal.wait(Duration::from_secs(20)));
        stopper.join().unwrap();
        assert!(!signal.wait(Duration::ZERO), "It has to stay stopped.");
    }

    #[test]
    fn the_command_is_quoted() {
        let path = std::path::Path::new(r"C:\Program Files\Soltex\CoolingHelper\SoltexCoolingHelper.exe");
        assert_eq!(command(path).unwrap(), r#""C:\Program Files\Soltex\CoolingHelper\SoltexCoolingHelper.exe" --service"#);
    }

    #[test]
    fn outside_the_service_manager_the_service_does_not_run() {
        fn never(_: &Signal) {
            panic!("The service's work ran in a test.");
        }
        assert_eq!(run(never).unwrap_err(), "Only Windows can start the helper as a service.");
    }
}

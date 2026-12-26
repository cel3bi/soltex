//! What Windows Security Center says about the antivirus, whichever one it is, and when that changes.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use windows::Win32::Foundation::{HANDLE, S_OK};
use windows::Win32::System::SecurityCenter::{
    WSC_SECURITY_PROVIDER_ANTIVIRUS, WSC_SECURITY_PROVIDER_HEALTH, WSC_SECURITY_PROVIDER_HEALTH_GOOD,
    WSC_SECURITY_PROVIDER_HEALTH_NOTMONITORED, WSC_SECURITY_PROVIDER_HEALTH_POOR, WSC_SECURITY_PROVIDER_HEALTH_SNOOZE,
};
use windows::Win32::System::Threading::LPTHREAD_START_ROUTINE;
use windows::core::{HRESULT, s, w};

use crate::library::system_function;

/// Windows' own verdict on the antivirus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowsHealth {
    Good,
    NotMonitored,
    Poor,
    Snoozed,
    /// Security Center didn't answer, or this Windows has none.
    #[default]
    Unknown,
}

impl WindowsHealth {
    pub fn name(self) -> &'static str {
        match self {
            Self::Good => "Good",
            Self::NotMonitored => "Not monitored",
            Self::Poor => "Poor",
            Self::Snoozed => "Snoozed",
            Self::Unknown => "Unknown",
        }
    }
}

type Health = unsafe extern "system" fn(u32, *mut WSC_SECURITY_PROVIDER_HEALTH) -> HRESULT;
type Register = unsafe extern "system" fn(*mut c_void, *mut HANDLE, LPTHREAD_START_ROUTINE, *mut c_void) -> HRESULT;
type Unregister = unsafe extern "system" fn(HANDLE) -> HRESULT;

struct Functions {
    health: Health,
    register: Register,
    unregister: Unregister,
}

/// Windows Server has no Security Center.
static FUNCTIONS: LazyLock<Option<Functions>> = LazyLock::new(|| {
    let library = w!("wscapi.dll");
    // SAFETY: the types are those Windows documents for these names.
    unsafe {
        Some(Functions {
            health: std::mem::transmute::<unsafe extern "system" fn() -> isize, Health>(system_function(
                library,
                s!("WscGetSecurityProviderHealth"),
            )?),
            register: std::mem::transmute::<unsafe extern "system" fn() -> isize, Register>(system_function(
                library,
                s!("WscRegisterForChanges"),
            )?),
            unregister: std::mem::transmute::<unsafe extern "system" fn() -> isize, Unregister>(system_function(
                library,
                s!("WscUnRegisterChanges"),
            )?),
        })
    }
});

/// Asks a service, so not on the UI thread.
pub(crate) fn antivirus_health() -> WindowsHealth {
    let Some(functions) = FUNCTIONS.as_ref() else { return WindowsHealth::Unknown };
    let mut health = WSC_SECURITY_PROVIDER_HEALTH::default();
    let result = unsafe { (functions.health)(WSC_SECURITY_PROVIDER_ANTIVIRUS.0 as u32, &mut health) };
    verdict(result, health)
}

fn verdict(result: HRESULT, health: WSC_SECURITY_PROVIDER_HEALTH) -> WindowsHealth {
    // While its service isn't running yet, as in the first minutes after signing in, Windows answers "poor" with a
    // success code that isn't S_OK.
    if result != S_OK {
        return WindowsHealth::Unknown;
    }
    match health {
        WSC_SECURITY_PROVIDER_HEALTH_GOOD => WindowsHealth::Good,
        WSC_SECURITY_PROVIDER_HEALTH_NOTMONITORED => WindowsHealth::NotMonitored,
        WSC_SECURITY_PROVIDER_HEALTH_POOR => WindowsHealth::Poor,
        WSC_SECURITY_PROVIDER_HEALTH_SNOOZE => WindowsHealth::Snoozed,
        _ => WindowsHealth::Unknown,
    }
}

type Listener = (usize, Arc<dyn Fn() + Send + Sync>);

/// Looked up by number, so a notice that arrives after its listener left finds nothing instead of freed memory.
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// Calls `changed` on one of Windows' threads whenever the state of any protection changes, until it is dropped.
pub(crate) struct ChangeNotices {
    handle: HANDLE,
    id: usize,
}

impl ChangeNotices {
    /// `None` when Windows can't tell.
    pub(crate) fn listen(changed: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let functions = FUNCTIONS.as_ref()?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        listeners(|all| all.push((id, changed)));
        let mut handle = HANDLE::default();
        let result = unsafe { (functions.register)(std::ptr::null_mut(), &mut handle, Some(on_change), id as *mut c_void) };
        // From here on, dropping it takes the listener out again.
        let notices = Self { handle, id };
        (result.is_ok() && !notices.handle.is_invalid()).then_some(notices)
    }
}

impl Drop for ChangeNotices {
    fn drop(&mut self) {
        listeners(|all| all.retain(|(id, _)| *id != self.id));
        if let Some(functions) = FUNCTIONS.as_ref()
            && !self.handle.is_invalid()
        {
            unsafe {
                let _ = (functions.unregister)(self.handle);
            }
        }
    }
}

fn listeners<T>(use_them: impl FnOnce(&mut Vec<Listener>) -> T) -> T {
    use_them(&mut LISTENERS.lock().unwrap_or_else(PoisonError::into_inner))
}

unsafe extern "system" fn on_change(context: *mut c_void) -> u32 {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let listener = listeners(|all| all.iter().find(|(id, _)| *id == context as usize).map(|(_, changed)| changed.clone()));
        if let Some(changed) = listener {
            changed();
        }
    }));
    0
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{E_FAIL, S_FALSE};

    use super::*;

    #[test]
    fn only_a_full_answer_counts() {
        assert_eq!(verdict(S_OK, WSC_SECURITY_PROVIDER_HEALTH_GOOD), WindowsHealth::Good);
        assert_eq!(verdict(S_OK, WSC_SECURITY_PROVIDER_HEALTH_POOR), WindowsHealth::Poor);
        assert_eq!(verdict(S_OK, WSC_SECURITY_PROVIDER_HEALTH(9)), WindowsHealth::Unknown);
        assert_eq!(verdict(S_FALSE, WSC_SECURITY_PROVIDER_HEALTH_POOR), WindowsHealth::Unknown);
        assert_eq!(verdict(E_FAIL, WSC_SECURITY_PROVIDER_HEALTH_GOOD), WindowsHealth::Unknown);
    }

    #[test]
    fn a_late_notice_finds_nobody() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (id, counted) = (usize::MAX, calls.clone());
        listeners(|all| {
            all.push((
                id,
                Arc::new(move || {
                    counted.fetch_add(1, Ordering::Relaxed);
                }),
            ));
        });
        let notices = ChangeNotices { handle: HANDLE::default(), id };
        unsafe { on_change(id as *mut c_void) };
        drop(notices);
        unsafe { on_change(id as *mut c_void) };
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_failing_listener_stays_on_this_side() {
        let id = usize::MAX - 1;
        listeners(|all| all.push((id, Arc::new(|| std::panic::resume_unwind(Box::new(()))))));
        assert_eq!(unsafe { on_change(id as *mut c_void) }, 0);
        drop(ChangeNotices { handle: HANDLE::default(), id });
    }

    /// Read by hand: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "asks this PC's Security Center"]
    fn real_notices() {
        println!("antivirus: {:?}", antivirus_health());
        let notices = ChangeNotices::listen(Arc::new(|| println!("changed"))).expect("Windows takes no listener");
        let id = notices.id;
        drop(notices);
        assert!(listeners(|all| all.iter().all(|(other, _)| *other != id)));
    }
}

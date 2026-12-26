//! The little of WMI that Microsoft Defender needs: read one object, call one method. Every wait can be stopped.

use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_PKT_PRIVACY, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4, VT_UI1};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_CONNECT_USE_MAX_WAIT, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_GENERIC_FLAG_TYPE, WBEM_S_TIMEDOUT, WbemLocator,
};
use windows::core::{BSTR, HRESULT, IUnknown, Interface, PCWSTR, Param, w};

use crate::com::Apartment;
use crate::outcome::Cancel;

/// How often a wait looks whether it should stop.
const SLICE: i32 = 200;
/// How long a finished call may take to hand over its result.
const ANSWER: i32 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Stopped,
    TimedOut,
    Windows(HRESULT),
}

impl From<windows::core::Error> for Failure {
    fn from(error: windows::core::Error) -> Self {
        Self::Windows(error.code())
    }
}

/// How long to wait, and what can end it sooner.
pub(crate) struct Patience<'a> {
    end: Instant,
    cancel: &'a Cancel,
}

impl<'a> Patience<'a> {
    pub(crate) fn new(limit: Duration, cancel: &'a Cancel) -> Self {
        Self { end: Instant::now() + limit, cancel }
    }

    fn check(&self) -> Result<(), Failure> {
        if self.cancel.cancelled() {
            Err(Failure::Stopped)
        } else if Instant::now() >= self.end {
            Err(Failure::TimedOut)
        } else {
            Ok(())
        }
    }
}

pub(crate) struct Wmi {
    services: IWbemServices,
    // Dropped last.
    _apartment: Apartment,
}

pub(crate) struct Object(IWbemClassObject);

impl Wmi {
    pub(crate) fn connect(namespace: &str) -> Result<Self, Failure> {
        let apartment = Apartment::enter();
        let nothing = BSTR::new();
        let services = unsafe {
            let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
            let limit = WBEM_FLAG_CONNECT_USE_MAX_WAIT.0;
            locator.ConnectServer(&BSTR::from(namespace), &nothing, &nothing, &nothing, limit, &nothing, None)?
        };
        speak_for_user(&services)?;
        Ok(Self { services, _apartment: apartment })
    }

    /// The first object of a class, or `None` if there is none.
    pub(crate) fn first(&self, class: &str, patience: &Patience) -> Result<Option<Object>, Failure> {
        let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_RETURN_IMMEDIATELY.0 | WBEM_FLAG_FORWARD_ONLY.0);
        let objects = unsafe { self.services.CreateInstanceEnum(&BSTR::from(class), flags, None) }?;
        speak_for_user(&objects)?;
        loop {
            patience.check()?;
            let (mut found, mut count) = ([None], 0);
            let result = unsafe { objects.Next(SLICE, &mut found, &mut count) };
            result.ok()?;
            if let [Some(object)] = found {
                return Ok(Some(Object(object)));
            }
            if !timed_out(result) {
                return Ok(None);
            }
        }
    }

    /// Calls a method that belongs to the class itself, and gives what it returned. Stopping only ends the waiting.
    pub(crate) fn call(&self, class: &str, method: &str, inputs: Vec<(PCWSTR, VARIANT)>, patience: &Patience) -> Result<u32, Failure> {
        let (path, flags) = (BSTR::from(class), WBEM_GENERIC_FLAG_TYPE::default());
        let name = BSTR::from(method);
        let mut running = None;
        unsafe {
            let mut definition = None;
            self.services.GetObject(&path, flags, None, Some(&mut definition), None)?;
            let definition: IWbemClassObject = definition.ok_or(Failure::Windows(windows::Win32::Foundation::E_POINTER))?;
            let (mut takes, mut gives) = (None, None);
            definition.GetMethod(PCWSTR(name.as_ptr()), 0, &mut takes, &mut gives)?;
            let arguments = match takes {
                Some(takes) => {
                    let arguments = takes.SpawnInstance(0)?;
                    for (name, value) in &inputs {
                        arguments.Put(*name, 0, value, 0)?;
                    }
                    Some(arguments)
                }
                None => None,
            };
            self.services.ExecMethod(&path, &name, WBEM_FLAG_RETURN_IMMEDIATELY, None, arguments.as_ref(), None, Some(&mut running))?;
        }
        let running = running.ok_or(Failure::Windows(windows::Win32::Foundation::E_POINTER))?;
        speak_for_user(&running)?;
        // The wrappers don't tell "not yet" from "done", so this asks the interface itself.
        let (call, functions) = (Interface::as_raw(&running), Interface::vtable(&running));
        loop {
            patience.check()?;
            let mut status = 0;
            let result = unsafe { (functions.GetCallStatus)(call, SLICE, &mut status) };
            result.ok()?;
            if !timed_out(result) {
                HRESULT(status).ok()?;
                break;
            }
        }
        // It is done, but what it returned can take a moment longer to arrive.
        let mut answer = std::ptr::null_mut();
        unsafe { (functions.GetResultObject)(call, ANSWER, &mut answer) }.ok()?;
        if answer.is_null() {
            return Ok(0);
        }
        // SAFETY: Windows handed the object over, and this lets go of it.
        let answer = Object(unsafe { IWbemClassObject::from_raw(answer) });
        Ok(answer.number(w!("ReturnValue")).unwrap_or(0))
    }
}

impl Object {
    fn get(&self, name: PCWSTR) -> Option<VARIANT> {
        let mut value = VARIANT::default();
        unsafe { self.0.Get(name, 0, &mut value, None, None) }.ok()?;
        Some(value)
    }

    pub(crate) fn text(&self, name: PCWSTR) -> Option<String> {
        let value = self.get(name)?;
        // SAFETY: the tag says which member is set.
        let text = (value.vt() == VT_BSTR).then(|| String::from_utf16_lossy(unsafe { &value.Anonymous.Anonymous.Anonymous.bstrVal }))?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    pub(crate) fn flag(&self, name: PCWSTR) -> Option<bool> {
        let value = self.get(name)?;
        // SAFETY: the tag says which member is set. Windows writes true as -1; anything but 0 counts.
        (value.vt() == VT_BOOL).then(|| unsafe { value.Anonymous.Anonymous.Anonymous.boolVal }.0 != 0)
    }

    pub(crate) fn number(&self, name: PCWSTR) -> Option<u32> {
        let value = self.get(name)?;
        // SAFETY: the tag says which member is set. WMI hands 32-bit numbers over as signed ones.
        let number = unsafe { &value.Anonymous.Anonymous.Anonymous };
        match value.vt() {
            VT_UI1 => Some(u32::from(unsafe { number.bVal })),
            VT_I4 => Some(unsafe { number.lVal } as u32),
            _ => None,
        }
    }
}

fn timed_out(result: HRESULT) -> bool {
    result.0 == WBEM_S_TIMEDOUT.0
}

/// Defender's part of WMI answers for the person asking, so the call has to carry who that is. This counts for one
/// interface of an object, so it takes that very interface and not a more general one.
fn speak_for_user(proxy: impl Param<IUnknown>) -> Result<(), Failure> {
    unsafe {
        CoSetProxyBlanket(
            proxy,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::E_INVALIDARG;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(60);

    /// Asks whether a registry key exists, the way Defender is asked to scan: a method of a class, with inputs.
    fn read_key(key: &str, patience: &Patience) -> Result<u32, Failure> {
        let inputs = vec![(w!("sSubKeyName"), VARIANT::from(BSTR::from(key))), (w!("sValueName"), VARIANT::from(BSTR::from("SystemRoot")))];
        Wmi::connect(r"ROOT\CIMV2")?.call("StdRegProv", "GetStringValue", inputs, patience)
    }

    #[test]
    fn methods_are_called_and_waited_for() {
        let cancel = Cancel::new();
        let patience = Patience::new(LIMIT, &cancel);
        assert_eq!(read_key(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", &patience), Ok(0));
        // What the method itself returns is passed on.
        assert_ne!(read_key(r"SOFTWARE\Soltex\No such key", &patience), Ok(0));
        let wmi = Wmi::connect(r"ROOT\CIMV2").unwrap();
        for (class, method) in [("NoSuchClass", "GetStringValue"), ("StdRegProv", "NoSuchMethod")] {
            assert!(matches!(wmi.call(class, method, Vec::new(), &patience), Err(Failure::Windows(_))));
        }
    }

    #[test]
    fn objects_are_read() {
        let cancel = Cancel::new();
        let patience = Patience::new(LIMIT, &cancel);
        let wmi = Wmi::connect(r"ROOT\CIMV2").unwrap();
        let windows = wmi.first("Win32_OperatingSystem", &patience).unwrap().unwrap();
        assert!(windows.text(w!("Caption")).unwrap().contains("Windows"));
        assert_eq!(windows.flag(w!("Primary")), Some(true));
        assert!(windows.number(w!("NumberOfProcesses")).unwrap() > 0);
        // Missing, or of another kind.
        assert!(
            windows.text(w!("NoSuchThing")).is_none() && windows.flag(w!("Caption")).is_none() && windows.number(w!("Caption")).is_none()
        );
        assert!(matches!(wmi.first("NoSuchClass", &patience), Err(Failure::Windows(_))));
        assert!(matches!(Wmi::connect(r"ROOT\NoSuchPlace"), Err(Failure::Windows(code)) if code != E_INVALIDARG));
    }

    #[test]
    fn waiting_ends_when_told_to() {
        let cancel = Cancel::new();
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        assert_eq!(read_key(key, &Patience::new(Duration::ZERO, &cancel)), Err(Failure::TimedOut));
        cancel.cancel();
        assert_eq!(read_key(key, &Patience::new(LIMIT, &cancel)), Err(Failure::Stopped));
    }
}

//! The graphics card's temperature and fans. Read only: the card's own driver keeps controlling its fans.

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::time::{Duration, Instant};

use soltex_win::wide;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{PCWSTR, s};

/// One reading. Fan values are `None` when the card doesn't report them.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphicsCardReading {
    pub name: String,
    pub temperature: f64,
    pub fan_percent: Option<i32>,
    pub fan_rpm: Option<i32>,
}

pub trait GraphicsCardSensor: Send {
    /// The first card's reading, or `None` when there is no supported card or it didn't answer.
    fn read(&mut self) -> Option<GraphicsCardReading>;
}

/// The management library reports nothing more after the driver was updated or restarted, until it is started again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// NVIDIA cards, through the management library the NVIDIA driver installs (nvml.dll in System32). Without an NVIDIA
/// driver every read returns `None`.
#[derive(Default)]
pub struct NvidiaSensor {
    library: Option<Library>,
    failed_at: Option<Instant>,
}

impl GraphicsCardSensor for NvidiaSensor {
    fn read(&mut self) -> Option<GraphicsCardReading> {
        if self.library.is_none() {
            if self.failed_at.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
                return None;
            }
            self.library = Library::start();
        }
        let reading = self.library.as_ref().and_then(Library::read);
        self.failed_at = reading.is_none().then(Instant::now);
        if reading.is_none() {
            self.library = None;
        }
        reading
    }
}

type Device = *mut c_void;

#[repr(C)]
struct FanSpeedInfo {
    version: c_uint,
    fan: c_uint,
    speed: c_uint,
}

struct Library {
    module: HMODULE,
    shutdown: unsafe extern "C" fn() -> c_int,
    temperature: unsafe extern "C" fn(Device, c_int, *mut c_uint) -> c_int,
    fan_percent: Option<unsafe extern "C" fn(Device, *mut c_uint) -> c_int>,
    fan_rpm: Option<unsafe extern "C" fn(Device, *mut FanSpeedInfo) -> c_int>,
    device: Device,
    name: String,
}

// SAFETY: the library may be called from any thread, and a device handle isn't tied to one.
unsafe impl Send for Library {}

struct Module(HMODULE);

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: the module was loaded by `start` and nothing from it is used afterwards.
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

/// Looks a function up and gives it the type it is declared with in NVIDIA's `nvml.h`.
macro_rules! function {
    ($module:expr, $name:literal) => {
        // SAFETY: the caller's type is the function's declaration; both are plain function pointers.
        GetProcAddress($module.0, s!($name)).map(|address| std::mem::transmute(address))
    };
}

impl Library {
    fn start() -> Option<Self> {
        let path = wide(soltex_win::paths::system32().join("nvml.dll"));
        // SAFETY: the signatures match nvml.h, every pointer passed is valid for its call, and the module stays loaded
        // until the last call (`Drop`).
        unsafe {
            let module = Module(LoadLibraryExW(PCWSTR(path.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?);
            let init: unsafe extern "C" fn() -> c_int = function!(module, "nvmlInit_v2")?;
            let shutdown: unsafe extern "C" fn() -> c_int = function!(module, "nvmlShutdown")?;
            let by_index: unsafe extern "C" fn(c_uint, *mut Device) -> c_int = function!(module, "nvmlDeviceGetHandleByIndex_v2")?;
            let get_name: Option<unsafe extern "C" fn(Device, *mut c_char, c_uint) -> c_int> = function!(module, "nvmlDeviceGetName");
            let temperature = function!(module, "nvmlDeviceGetTemperature")?;
            if init() != 0 {
                return None;
            }
            let mut device = std::ptr::null_mut();
            if by_index(0, &mut device) != 0 {
                shutdown();
                return None;
            }
            let mut name = [0 as c_char; 96];
            let named = get_name.is_some_and(|get| get(device, name.as_mut_ptr(), name.len() as c_uint) == 0);
            let name: Vec<u8> = name.iter().take_while(|c| named && **c != 0).map(|c| *c as u8).collect();
            let name = String::from_utf8_lossy(&name).trim().to_owned();
            Some(Self {
                shutdown,
                temperature,
                fan_percent: function!(module, "nvmlDeviceGetFanSpeed"),
                fan_rpm: function!(module, "nvmlDeviceGetFanSpeedRPM"),
                device,
                name: if name.is_empty() { "Graphics card".into() } else { name },
                module: std::mem::ManuallyDrop::new(module).0,
            })
        }
    }

    fn read(&self) -> Option<GraphicsCardReading> {
        const VERSION: c_uint = size_of::<FanSpeedInfo>() as c_uint | 1 << 24;
        let (mut degrees, mut percent) = (0, 0);
        let mut speed = FanSpeedInfo { version: VERSION, fan: 0, speed: 0 };
        // SAFETY: as in `start`; the device handle is valid until the shutdown in `Drop`.
        unsafe {
            if (self.temperature)(self.device, 0, &mut degrees) != 0 {
                return None;
            }
            Some(GraphicsCardReading {
                name: self.name.clone(),
                temperature: f64::from(degrees),
                fan_percent: self.fan_percent.filter(|get| get(self.device, &mut percent) == 0).map(|_| percent.min(100) as i32),
                fan_rpm: self.fan_rpm.filter(|get| get(self.device, &mut speed) == 0).map(|_| speed.speed.min(20_000) as i32),
            })
        }
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the library was started once and is shut down once, before its module goes.
        unsafe {
            (self.shutdown)();
        }
        drop(Module(self.module));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Works with and without an NVIDIA driver: a reading, when there is one, is believable.
    #[test]
    fn reads_a_card_or_nothing() {
        if let Some(card) = NvidiaSensor::default().read() {
            assert!(!card.name.is_empty());
            assert!((0.0..=130.0).contains(&card.temperature), "{}", card.temperature);
        }
    }
}

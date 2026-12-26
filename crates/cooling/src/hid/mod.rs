//! The coolers' USB (HID) interfaces.

mod windows;

use std::io;
use std::sync::Arc;
use std::time::Duration;

pub use self::windows::WindowsHidBus;

/// One HID interface as Windows lists it. Report lengths include the leading report-id byte.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HidDeviceInfo {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub release: u16,
    pub product: Option<String>,
    pub input_report_length: usize,
    pub output_report_length: usize,
    pub usage_page: u16,
    pub usage: u16,
}

/// An open HID interface. A report's first byte is its report id, as these coolers use it: the message type. Reading and
/// writing may happen at the same time from two threads.
pub trait HidChannel: Send + Sync {
    /// Sends one output report, zero-padded to the device's report length.
    fn write(&self, report: &[u8]) -> io::Result<()>;

    /// The next input report, or `None` when none arrived within `timeout`.
    fn read(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>>;

    /// Makes a read that is waiting return, and later ones return at once.
    fn close(&self);
}

/// Finds and opens HID interfaces.
pub trait HidBus: Send {
    /// The interfaces of one maker's devices.
    fn find(&self, vendor_id: u16) -> Vec<HidDeviceInfo>;

    /// Opens the interface for reading and writing.
    fn open(&self, device: &HidDeviceInfo) -> io::Result<Arc<dyn HidChannel>>;
}

//! HID through Windows' own HID class driver (hid.dll and SetupAPI): the same access any game controller gets, so it
//! needs no driver, no package and no administrator rights.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use soltex_win::{from_wide, wide};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidD_GetProductString, HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::core::PCWSTR;

use super::{HidBus, HidChannel, HidDeviceInfo};
use crate::overlapped::{Event, Handle, plain, request};

/// The coolers answer within milliseconds; a device that takes longer than this is gone or stuck.
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);

pub struct WindowsHidBus;

impl HidBus for WindowsHidBus {
    fn find(&self, vendor_id: u16) -> Vec<HidDeviceInfo> {
        interface_paths().iter().filter_map(|path| describe(path, vendor_id)).collect()
    }

    fn open(&self, device: &HidDeviceInfo) -> io::Result<Arc<dyn HidChannel>> {
        let file = open(&device.path, (GENERIC_READ | GENERIC_WRITE).0, FILE_FLAG_OVERLAPPED)
            .map_err(|error| io::Error::new(error.kind(), format!("The device could not be opened ({error}).")))?;
        let (input, output) = (device.input_report_length.max(2), device.output_report_length);
        Ok(Arc::new(Channel { file, stop: Event::new()?, input, output }))
    }
}

fn open(path: &str, access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> io::Result<Handle> {
    let path = wide(path);
    // SAFETY: `path` is terminated and outlives the call; the returned handle is owned by the wrapper.
    let handle =
        unsafe { CreateFileW(PCWSTR(path.as_ptr()), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, flags, None) };
    handle.map(Handle::new).map_err(|error| plain(&error))
}

struct DeviceList(HDEVINFO);

impl Drop for DeviceList {
    fn drop(&mut self) {
        // SAFETY: the list came from SetupDiGetClassDevsW and is destroyed once.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn interface_paths() -> Vec<String> {
    let mut paths = Vec::new();
    // SAFETY: every structure passed carries its size, and the list outlives the loop.
    unsafe {
        let class = HidD_GetHidGuid();
        let Ok(list) = SetupDiGetClassDevsW(Some(&class), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else {
            return paths;
        };
        let list = DeviceList(list);
        for index in 0.. {
            let mut data = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(list.0, None, &class, index, &mut data).is_err() {
                break;
            }
            paths.extend(interface_path(list.0, &data));
        }
    }
    paths
}

/// # Safety
/// `data` must come from `list`.
unsafe fn interface_path(list: HDEVINFO, data: &SP_DEVICE_INTERFACE_DATA) -> Option<String> {
    let mut needed = 0;
    // SAFETY: the first call only asks for the size; the second gets a buffer of that size, aligned for the structure.
    unsafe {
        let _ = SetupDiGetDeviceInterfaceDetailW(list, data, None, 0, Some(&mut needed), None);
        let size = needed as usize;
        if !(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>()..=8192).contains(&size) {
            return None;
        }
        let mut buffer = vec![0_u32; size.div_ceil(4)];
        let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        SetupDiGetDeviceInterfaceDetailW(list, data, Some(detail), needed, None, None).ok()?;
        // The path follows the size field.
        let path = std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>().add(2), size / 2 - 2);
        Some(from_wide(path))
    }
}

/// Reads an interface's ids and report sizes without opening it for reading or writing; `None` for other makers.
fn describe(path: &str, vendor_id: u16) -> Option<HidDeviceInfo> {
    let file = open(path, 0, FILE_FLAGS_AND_ATTRIBUTES(0)).ok()?;
    let mut attributes = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
    let mut caps = HIDP_CAPS::default();
    let mut name = [0_u16; 128];
    // SAFETY: the handle is open for the whole block, the buffers match the sizes given, and the parsed data is freed.
    unsafe {
        if HidD_GetAttributes(file.raw(), &mut attributes) == 0 || attributes.VendorID != vendor_id {
            return None;
        }
        let mut parsed = PHIDP_PREPARSED_DATA::default();
        if HidD_GetPreparsedData(file.raw(), &mut parsed) != 0 {
            if HidP_GetCaps(parsed, &mut caps) != HIDP_STATUS_SUCCESS {
                caps = HIDP_CAPS::default();
            }
            let _ = HidD_FreePreparsedData(parsed);
        }
        if HidD_GetProductString(file.raw(), name.as_mut_ptr().cast(), size_of_val(&name) as u32) == 0 {
            name[0] = 0;
        }
    }
    let product = from_wide(&name).trim().to_owned();
    Some(HidDeviceInfo {
        path: path.to_owned(),
        vendor_id: attributes.VendorID,
        product_id: attributes.ProductID,
        release: attributes.VersionNumber,
        product: (!product.is_empty()).then_some(product),
        input_report_length: caps.InputReportByteLength.into(),
        output_report_length: caps.OutputReportByteLength.into(),
        usage_page: caps.UsagePage,
        usage: caps.Usage,
    })
}

/// Windows hands every open handle its own copy of each input report, so another program reading the same device does not
/// take reports away from this one.
struct Channel {
    file: Handle,
    stop: Event,
    input: usize,
    output: usize,
}

impl HidChannel for Channel {
    fn write(&self, report: &[u8]) -> io::Result<()> {
        let mut buffer = report.to_vec();
        buffer.resize(self.output.max(report.len()), 0);
        // SAFETY: `buffer` lives until `request` returns, which is after the write is over.
        let sent = unsafe { request(&self.file, WRITE_TIMEOUT, &self.stop, |o| WriteFile(self.file.raw(), Some(&buffer), None, Some(o))) }?;
        sent.map(|_| ()).ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "The device didn't answer in time."))
    }

    fn read(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let mut buffer = vec![0_u8; self.input];
        let (data, length) = (buffer.as_mut_ptr(), buffer.len());
        // SAFETY: as in `write`; nothing else looks at `buffer` while the read runs.
        let read = unsafe {
            request(&self.file, timeout, &self.stop, |o| {
                ReadFile(self.file.raw(), Some(std::slice::from_raw_parts_mut(data, length)), None, Some(o))
            })
        }?;
        Ok(read.filter(|count| *count > 0).map(|count| {
            buffer.truncate(count);
            buffer
        }))
    }

    fn close(&self) {
        self.stop.set();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only lists; nothing is opened for reading or writing. Works with or without any HID device.
    #[test]
    fn listing_filters_by_maker() {
        for device in WindowsHidBus.find(0x1E71) {
            assert_eq!(device.vendor_id, 0x1E71);
            assert!(device.path.starts_with(r"\\?\"));
        }
    }

    #[test]
    fn a_missing_device_says_so() {
        let device = HidDeviceInfo { path: r"\\?\hid#nothing".into(), ..HidDeviceInfo::default() };
        let error = WindowsHidBus.open(&device).err().unwrap();
        assert!(error.to_string().starts_with("The device could not be opened ("));
    }
}

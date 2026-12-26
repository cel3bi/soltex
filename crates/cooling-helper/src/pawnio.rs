//! The PawnIO driver (pawnio.eu), through its device interface. PawnIO runs small signed modules in the kernel; each one
//! allows only the hardware access it was written for. The modules are embedded from the `modules` folder.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows::Win32::System::IO::DeviceIoControl;

pub const LPC_IO: &[u8] = include_bytes!("../modules/LpcIO.bin");
pub const INTEL_MSR: &[u8] = include_bytes!("../modules/IntelMSR.bin");
pub const AMD_FAMILY_10: &[u8] = include_bytes!("../modules/AMDFamily10.bin");
pub const AMD_FAMILY_17: &[u8] = include_bytes!("../modules/AMDFamily17.bin");

const DEVICE: &str = r"\\?\GLOBALROOT\Device\PawnIO";
const LOAD: u32 = control_code(0x821);
const EXECUTE: u32 = control_code(0x841);
/// Function names are sent in a field of this size, ending in a zero.
const NAME: usize = 32;

/// `CTL_CODE` for PawnIO's device type with buffered data and any access.
const fn control_code(function: u32) -> u32 {
    (41394 << 16) | (function << 2)
}

/// A PawnIO module that is loaded and ready.
pub trait Module: Send {
    /// Runs one of the module's functions. Fails unless it filled all of `outputs`.
    fn call(&self, function: &str, inputs: &[u64], outputs: &mut [u64]) -> Result<(), String>;
}

/// One open handle to PawnIO holds one module; closing it unloads the module.
pub struct PawnIoModule(File);

impl PawnIoModule {
    pub fn load(module: &[u8]) -> Result<Self, String> {
        let share = (FILE_SHARE_READ | FILE_SHARE_WRITE).0;
        let device = OpenOptions::new().read(true).write(true).share_mode(share).open(DEVICE).map_err(|error| {
            if error.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) {
                "Windows didn't let the helper use PawnIO."
            } else {
                "PawnIO isn't installed or isn't running, so the motherboard can't be read."
            }
        })?;
        control(&device, LOAD, module, &mut []).map_err(|_| "PawnIO refused one of the helper's modules.")?;
        Ok(Self(device))
    }
}

impl Module for PawnIoModule {
    fn call(&self, function: &str, inputs: &[u64], outputs: &mut [u64]) -> Result<(), String> {
        let failed = || format!("PawnIO couldn't run {function}.");
        let mut answer = vec![0; outputs.len() * 8];
        let moved = control(&self.0, EXECUTE, &message(function, inputs), &mut answer).map_err(|_| failed())?;
        if moved != answer.len() {
            return Err(failed());
        }
        for (output, bytes) in outputs.iter_mut().zip(answer.as_chunks::<8>().0) {
            *output = u64::from_le_bytes(*bytes);
        }
        Ok(())
    }
}

fn message(function: &str, inputs: &[u64]) -> Vec<u8> {
    debug_assert!(function.len() < NAME);
    let mut message = function.as_bytes().to_vec();
    message.resize(NAME, 0);
    message.extend(inputs.iter().flat_map(|input| input.to_le_bytes()));
    message
}

/// Returns how many bytes were written to `output`.
fn control(device: &File, code: u32, input: &[u8], output: &mut [u8]) -> windows::core::Result<usize> {
    let mut moved = 0;
    let (out, room) = if output.is_empty() { (None, 0) } else { (Some(output.as_mut_ptr().cast()), output.len() as u32) };
    // SAFETY: the device was opened without overlapped I/O, so the call is over when it returns, and both buffers outlive it.
    unsafe {
        let device = HANDLE(device.as_raw_handle());
        DeviceIoControl(device, code, Some(input.as_ptr().cast()), input.len() as u32, out, room, Some(&mut moved), None)?;
    }
    Ok(moved as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_have_the_documented_form() {
        assert_eq!((LOAD, EXECUTE), (0xA1B2_2084, 0xA1B2_2104));
        let message = message("ioctl_pio_outb", &[0x295, 0x4E]);
        assert_eq!(message.len(), 32 + 16);
        assert_eq!(&message[..15], b"ioctl_pio_outb\0");
        assert_eq!(message[32..40], 0x295u64.to_le_bytes());
        assert_eq!(message[40..], 0x4Eu64.to_le_bytes());
    }

    #[test]
    fn the_modules_are_the_ones_the_helper_calls() {
        for (module, functions) in [
            (
                LPC_IO,
                &["ioctl_select_slot", "ioctl_find_bars", "ioctl_superio_inb", "ioctl_superio_outb", "ioctl_pio_inb", "ioctl_pio_outb"][..],
            ),
            (INTEL_MSR, &["ioctl_read_msr"]),
            (AMD_FAMILY_17, &["ioctl_read_smn"]),
            (AMD_FAMILY_10, &["ioctl_read_miscctl", "ioctl_read_smu"]),
        ] {
            for function in functions {
                assert!(function.len() < NAME);
                assert!(module.windows(function.len()).any(|part| part == function.as_bytes()), "{function} is missing");
            }
        }
    }
}

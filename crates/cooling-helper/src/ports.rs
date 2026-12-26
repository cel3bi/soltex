//! The two places a super I/O chip can answer at (ports 2E/2F and 4E/4F), shared politely with other programs.

use std::ops::{Deref, DerefMut};

use soltex_win::wide;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Threading::{
    CreateMutexW, MUTEX_MODIFY_STATE, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::pawnio::Module;

/// One place a super I/O chip can answer at. Everything but `acquire` and `index_port` needs the bus to be held.
pub trait Ports: Send {
    /// Keeps other monitoring programs off the bus until `release`. Fails when one of them holds on to it.
    fn acquire(&mut self) -> Result<(), String>;
    fn release(&mut self);

    /// 2E or 4E: the port that takes a configuration register's number. The next one holds its value.
    fn index_port(&self) -> u16;
    fn config_read(&mut self, register: u8) -> Result<u8, String>;
    fn config_write(&mut self, register: u8, value: u8) -> Result<(), String>;

    /// Allows the ports the chip answers at, found by looking through all its devices while it is in configuration mode.
    /// Leaves another device selected.
    fn allow_found_ports(&mut self) -> Result<(), String>;
    fn read(&mut self, port: u16) -> Result<u8, String>;
    fn write(&mut self, port: u16, value: u8) -> Result<(), String>;
}

/// The bus while this program has it to itself.
pub struct Held<'a>(&'a mut dyn Ports);

pub fn hold(ports: &mut dyn Ports) -> Result<Held<'_>, String> {
    ports.acquire()?;
    Ok(Held(ports))
}

impl<'a> Deref for Held<'a> {
    type Target = dyn Ports + 'a;
    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// A named mutex other monitoring programs use too.
pub struct SharedMutex(HANDLE);

// SAFETY: a kernel handle isn't tied to a thread. Taking and releasing happen inside one call, so on one thread.
unsafe impl Send for SharedMutex {}

impl SharedMutex {
    pub const ISA_BUS: &str = r"Global\Access_ISABUS.HTP.Method";
    pub const PCI: &str = r"Global\Access_PCI";

    pub fn open(name: &str) -> Result<Self, String> {
        let name = wide(name);
        // Whoever makes it first has to let programs without administrator rights take it too.
        let access = wide("D:(A;;0x1f0001;;;WD)");
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the strings and the descriptor outlive the calls that use them, and the descriptor is freed once.
        let opened = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(access.as_ptr()), SDDL_REVISION_1, &mut descriptor, None)
                .and_then(|()| {
                    let security = SECURITY_ATTRIBUTES {
                        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                        lpSecurityDescriptor: descriptor.0,
                        bInheritHandle: false.into(),
                    };
                    let made = CreateMutexW(Some(&security), false, PCWSTR(name.as_ptr()));
                    LocalFree(Some(HLOCAL(descriptor.0)));
                    made
                })
                // One that exists may allow less than everything.
                .or_else(|_| OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE, false, PCWSTR(name.as_ptr())))
        };
        opened.map(Self).map_err(|_| "The fan chip can't be shared with other monitoring programs.".into())
    }

    pub fn acquire(&self) -> Result<(), String> {
        // SAFETY: the handle is valid for as long as `self`.
        let waited = unsafe { WaitForSingleObject(self.0, 500) };
        // Abandoned: a program ended without releasing it. It is ours now all the same.
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            Ok(())
        } else {
            Err("Another monitoring program is keeping the hardware busy.".into())
        }
    }

    pub fn release(&self) {
        // SAFETY: as in `acquire`. Releasing one this thread doesn't own only fails.
        unsafe {
            let _ = ReleaseMutex(self.0);
        }
    }
}

impl Drop for SharedMutex {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The real ports, through PawnIO's LpcIO module, which allows only the chip's own ports.
pub struct LpcPorts {
    module: Box<dyn Module>,
    bus: SharedMutex,
    index_port: u16,
}

impl LpcPorts {
    pub const SLOTS: [u16; 2] = [0x2E, 0x4E];

    /// `module` has to be a copy of its own: it remembers the slot and the ports it found.
    pub fn open(module: Box<dyn Module>, slot: usize) -> Result<Self, String> {
        module.call("ioctl_select_slot", &[slot as u64], &mut [])?;
        Ok(Self { module, bus: SharedMutex::open(SharedMutex::ISA_BUS)?, index_port: Self::SLOTS[slot] })
    }

    fn get(&self, function: &str, from: u64) -> Result<u8, String> {
        let mut value = [0];
        self.module.call(function, &[from], &mut value)?;
        Ok(value[0] as u8)
    }
}

impl Ports for LpcPorts {
    fn acquire(&mut self) -> Result<(), String> {
        self.bus.acquire()
    }
    fn release(&mut self) {
        self.bus.release();
    }
    fn index_port(&self) -> u16 {
        self.index_port
    }
    fn config_read(&mut self, register: u8) -> Result<u8, String> {
        self.get("ioctl_superio_inb", register.into())
    }
    fn config_write(&mut self, register: u8, value: u8) -> Result<(), String> {
        self.module.call("ioctl_superio_outb", &[register.into(), value.into()], &mut [])
    }
    fn allow_found_ports(&mut self) -> Result<(), String> {
        self.module.call("ioctl_find_bars", &[], &mut [])
    }
    fn read(&mut self, port: u16) -> Result<u8, String> {
        self.get("ioctl_pio_inb", port.into())
    }
    fn write(&mut self, port: u16, value: u8) -> Result<(), String> {
        self.module.call("ioctl_pio_outb", &[port.into(), value.into()], &mut [])
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    type Calls = Arc<Mutex<Vec<(String, Vec<u64>)>>>;
    struct Recorder(Calls);

    impl Module for Recorder {
        fn call(&self, function: &str, inputs: &[u64], outputs: &mut [u64]) -> Result<(), String> {
            self.0.lock().unwrap().push((function.to_owned(), inputs.to_vec()));
            outputs.fill(0x1C3);
            Ok(())
        }
    }

    #[test]
    fn the_module_gets_what_its_functions_expect() {
        let calls = Calls::default();
        let name = format!(r"Local\SoltexTests.Bus.{}", std::process::id());
        let mut ports = LpcPorts::open(Box::new(Recorder(calls.clone())), 1).unwrap();
        ports.bus = SharedMutex::open(&name).unwrap(); // not the one real programs use
        let mut held = hold(&mut ports).unwrap();
        assert_eq!(held.index_port(), 0x4E);
        assert_eq!((held.config_read(0x20), held.read(0x295)), (Ok(0xC3), Ok(0xC3)));
        held.config_write(7, 0x0B).unwrap();
        held.write(0x296, 0x4E).unwrap();
        held.allow_found_ports().unwrap();
        drop(held);
        let expected: [(&str, &[u64]); 6] = [
            ("ioctl_select_slot", &[1]),
            ("ioctl_superio_inb", &[0x20]),
            ("ioctl_pio_inb", &[0x295]),
            ("ioctl_superio_outb", &[7, 0x0B]),
            ("ioctl_pio_outb", &[0x296, 0x4E]),
            ("ioctl_find_bars", &[]),
        ];
        assert!(calls.lock().unwrap().iter().map(|(name, inputs)| (name.as_str(), inputs.as_slice())).eq(expected));
    }

    #[test]
    fn a_shared_mutex_keeps_others_out_until_it_is_released() {
        let name = format!(r"Local\SoltexTests.Mutex.{}", std::process::id());
        let mutex = SharedMutex::open(&name).unwrap();
        let other = || {
            let name = name.clone();
            std::thread::spawn(move || {
                let mutex = SharedMutex::open(&name).unwrap();
                mutex.acquire().map(|()| mutex.release())
            })
            .join()
            .unwrap()
        };
        mutex.acquire().unwrap();
        assert_eq!(other().unwrap_err(), "Another monitoring program is keeping the hardware busy.");
        mutex.release();
        assert_eq!(other(), Ok(()));
        // A program that ended while holding it doesn't block anyone.
        let left = name.clone();
        std::thread::spawn(move || std::mem::forget(SharedMutex::open(&left).map(|mutex| mutex.acquire()))).join().unwrap();
        assert_eq!(mutex.acquire(), Ok(()));
        mutex.release();
    }
}

//! The processor's temperature: Intel's package sensor (Software Developer's Manual volume 4, and Linux's coretemp) or
//! AMD's control temperature, Tctl (Linux's k10temp).

use std::arch::x86_64::__cpuid;

use windows::Win32::System::SystemInformation::GROUP_AFFINITY;
use windows::Win32::System::Threading::{GetActiveProcessorCount, GetActiveProcessorGroupCount, GetCurrentThread, SetThreadGroupAffinity};

use crate::pawnio::{AMD_FAMILY_10, AMD_FAMILY_17, INTEL_MSR, Module};
use crate::ports::SharedMutex;

const TEMPERATURE_TARGET: u64 = 0x1A2;
const PACKAGE_STATUS: u64 = 0x1B1;
const CORE_STATUS: u64 = 0x19C;
/// AMD's temperature register, and where each generation keeps it.
const ZEN: u64 = 0x0005_9800;
const FAMILY_15_LATE: u64 = 0xD820_0CA4;
const FAMILY_10: u64 = 0xA4;

/// Reads the temperature in °C.
pub trait Processor: Send {
    fn temperature(&mut self) -> Result<f64, String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// With a sensor for the whole package.
    Intel,
    /// With sensors in each core only.
    IntelCores,
    /// Family 17h and later.
    AmdZen,
    /// Family 15h, models 60h and later.
    AmdFamily15Late,
    /// Families 10h to 16h.
    AmdFamily10,
}

impl Kind {
    /// This PC's processor; `None` for one without a known sensor.
    pub fn detect() -> Option<Self> {
        // Leaves 0 and 1 exist on every 64-bit processor.
        #[allow(unused_unsafe, reason = "safe to call in newer versions of Rust only")]
        let leaf = |number| unsafe { __cpuid(number) };
        let first = leaf(0);
        let mut vendor = [0; 12];
        for (part, register) in vendor.as_chunks_mut::<4>().0.iter_mut().zip([first.ebx, first.edx, first.ecx]) {
            *part = register.to_le_bytes();
        }
        let thermal = if first.eax >= 6 { leaf(6).eax } else { 0 };
        Self::of(&vendor, leaf(1).eax, thermal)
    }

    /// From the vendor, the family and model (leaf 1) and the thermal features (leaf 6).
    fn of(vendor: &[u8; 12], signature: u32, thermal: u32) -> Option<Self> {
        let base = (signature >> 8) & 0xF;
        let family = if base == 0xF { base + ((signature >> 20) & 0xFF) } else { base };
        let model = ((signature >> 4) & 0xF) | ((signature >> 12) & 0xF0);
        match (vendor, family) {
            (b"GenuineIntel", _) if thermal & (1 << 6) != 0 => Some(Self::Intel),
            (b"GenuineIntel", _) if thermal & 1 != 0 => Some(Self::IntelCores),
            (b"AuthenticAMD", 0x17..=0x1A) => Some(Self::AmdZen),
            (b"AuthenticAMD", 0x15) if (0x60..0x80).contains(&model) => Some(Self::AmdFamily15Late),
            (b"AuthenticAMD", 0x10..=0x16) => Some(Self::AmdFamily10),
            _ => None,
        }
    }

    pub fn module(self) -> &'static [u8] {
        match self {
            Self::Intel | Self::IntelCores => INTEL_MSR,
            Self::AmdZen => AMD_FAMILY_17,
            Self::AmdFamily15Late | Self::AmdFamily10 => AMD_FAMILY_10,
        }
    }
}

/// The sensor of a known kind of processor, through its PawnIO module.
pub struct Sensor {
    kind: Kind,
    module: Box<dyn Module>,
    /// Shared with other programs that read AMD's registers, which takes two steps.
    pci: Option<SharedMutex>,
}

impl Sensor {
    pub fn new(kind: Kind, module: Box<dyn Module>) -> Result<Self, String> {
        let shared = matches!(kind, Kind::AmdZen | Kind::AmdFamily15Late | Kind::AmdFamily10);
        let pci = if shared { Some(SharedMutex::open(SharedMutex::PCI)?) } else { None };
        Ok(Self { kind, module, pci })
    }

    fn get(&self, function: &str, inputs: &[u64]) -> Result<u64, String> {
        let mut value = [0];
        self.module.call(function, inputs, &mut value)?;
        Ok(value[0])
    }

    fn amd(&self, function: &str, inputs: &[u64]) -> Result<u32, String> {
        if let Some(pci) = &self.pci {
            pci.acquire()?;
        }
        let value = self.get(function, inputs);
        if let Some(pci) = &self.pci {
            pci.release();
        }
        Ok(value? as u32)
    }

    fn msr(&self, register: u64) -> Result<u64, String> {
        self.get("ioctl_read_msr", &[register])
    }
}

const NO_READING: &str = "The processor didn't report a temperature.";

impl Processor for Sensor {
    fn temperature(&mut self) -> Result<f64, String> {
        let temperature = match self.kind {
            Kind::Intel => intel(self.msr(TEMPERATURE_TARGET)?, self.msr(PACKAGE_STATUS)?),
            Kind::IntelCores => hottest_core(&|| {
                let status = self.msr(CORE_STATUS)?;
                // Bit 31: the reading is valid.
                Ok(if status & (1 << 31) == 0 { None } else { intel(self.msr(TEMPERATURE_TARGET)?, status) })
            })?,
            Kind::AmdZen => Some(amd(self.amd("ioctl_read_smn", &[ZEN])?, true)),
            Kind::AmdFamily15Late => Some(amd(self.amd("ioctl_read_smu", &[FAMILY_15_LATE])?, true)),
            Kind::AmdFamily10 => Some(amd(self.amd("ioctl_read_miscctl", &[0, FAMILY_10])?, false)),
        };
        temperature.filter(|value| *value > 0.0).ok_or_else(|| NO_READING.into())
    }
}

/// The sensor counts down from the temperature the processor slows itself at.
fn intel(target: u64, status: u64) -> Option<f64> {
    let (limit, below) = ((target >> 16) & 0xFF, (status >> 16) & 0x7F);
    (limit != 0 && limit >= below).then(|| (limit - below) as f64)
}

/// `wide`: the register has a bit for the range that starts at -49 °C. The two bits below it mean the same.
fn amd(value: u32, wide: bool) -> f64 {
    let shifted = (wide && value & 0x8_0000 != 0) || value & 0x3_0000 == 0x3_0000;
    f64::from(value >> 21) * 0.125 - if shifted { 49.0 } else { 0.0 }
}

/// Runs `read` on every logical processor and keeps the highest value.
fn hottest_core(read: &dyn Fn() -> Result<Option<f64>, String>) -> Result<Option<f64>, String> {
    let mut hottest: Option<f64> = None;
    let mut before = GROUP_AFFINITY::default();
    // SAFETY: plain calls on this thread, with structures that outlive them.
    unsafe {
        let thread = GetCurrentThread();
        let mut result = Ok(());
        let mut moved = false;
        'groups: for group in 0..GetActiveProcessorGroupCount() {
            for number in 0..GetActiveProcessorCount(group) {
                let one = GROUP_AFFINITY { Mask: 1 << number, Group: group, ..Default::default() };
                let previous = (!moved).then_some(&raw mut before);
                if !SetThreadGroupAffinity(thread, &one, previous).as_bool() {
                    continue;
                }
                moved = true;
                match read() {
                    Ok(value) => hottest = hottest.into_iter().chain(value).reduce(f64::max),
                    Err(problem) => {
                        result = Err(problem);
                        break 'groups;
                    }
                }
            }
        }
        if moved {
            let _ = SetThreadGroupAffinity(thread, &before, None);
        }
        result?;
    }
    Ok(hottest)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const INTEL: &[u8; 12] = b"GenuineIntel";
    const AMD: &[u8; 12] = b"AuthenticAMD";

    /// Answers with the value set for the last input.
    struct Registers(&'static str, Vec<(u64, u64)>);

    impl Module for Registers {
        fn call(&self, function: &str, inputs: &[u64], outputs: &mut [u64]) -> Result<(), String> {
            assert_eq!(function, self.0);
            let found = self.1.iter().find(|(register, _)| Some(register) == inputs.last());
            outputs[0] = found.ok_or("The register isn't allowed.")?.1;
            Ok(())
        }
    }

    fn sensor(kind: Kind, function: &'static str, registers: &[(u64, u64)]) -> Sensor {
        Sensor { kind, module: Box::new(Registers(function, registers.to_vec())), pci: None }
    }

    #[test]
    fn processors_are_told_apart_by_family_and_model() {
        for (vendor, signature, thermal, kind) in [
            (INTEL, 0x000B_0671, 0x77, Some(Kind::Intel)),
            (INTEL, 0x0001_06E5, 0x03, Some(Kind::IntelCores)),
            (INTEL, 0x0000_0F43, 0x00, None),
            (AMD, 0x00A2_0F10, 0, Some(Kind::AmdZen)),
            (AMD, 0x00B4_0F40, 0, Some(Kind::AmdZen)),
            (AMD, 0x0080_0F11, 0, Some(Kind::AmdZen)),
            (AMD, 0x0066_0F51, 0, Some(Kind::AmdFamily15Late)),
            (AMD, 0x0060_0F20, 0, Some(Kind::AmdFamily10)),
            (AMD, 0x0010_0F43, 0, Some(Kind::AmdFamily10)),
            (AMD, 0x0002_0FB1, 0, None),
            (b"CentaurHauls", 0x0000_06FA, 0x41, None),
        ] {
            assert_eq!(Kind::of(vendor, signature, thermal), kind, "{signature:08X}");
        }
        Kind::detect(); // runs on any 64-bit PC, whatever it finds
    }

    #[test]
    fn intel_counts_down_from_its_limit() {
        let mut package = sensor(Kind::Intel, "ioctl_read_msr", &[(0x1A2, 0x0064_0000), (0x1B1, 0x8837_0000)]);
        assert_eq!(package.temperature(), Ok(45.0));
        let mut unknown = sensor(Kind::Intel, "ioctl_read_msr", &[(0x1A2, 0), (0x1B1, 0x8837_0000)]);
        assert_eq!(unknown.temperature().unwrap_err(), NO_READING);
        let mut core = sensor(Kind::IntelCores, "ioctl_read_msr", &[(0x1A2, 0x0069_0000), (0x19C, 0x8828_0000)]);
        assert_eq!(core.temperature(), Ok(65.0));
        let mut invalid = sensor(Kind::IntelCores, "ioctl_read_msr", &[(0x1A2, 0x0069_0000), (0x19C, 0x0828_0000)]);
        assert_eq!(invalid.temperature().unwrap_err(), NO_READING);
    }

    #[test]
    fn amd_has_two_ranges() {
        let raw = |eighths: u64| eighths << 21;
        let read = |kind, function, register, value| sensor(kind, function, &[(register, value)]).temperature();
        assert_eq!(read(Kind::AmdZen, "ioctl_read_smn", 0x59800, raw(500)), Ok(62.5));
        assert_eq!(read(Kind::AmdZen, "ioctl_read_smn", 0x59800, raw(892) | 0x8_0000), Ok(62.5));
        assert_eq!(read(Kind::AmdZen, "ioctl_read_smn", 0x59800, raw(892) | 0x3_0000), Ok(62.5));
        assert_eq!(read(Kind::AmdFamily15Late, "ioctl_read_smu", 0xD820_0CA4, raw(400)), Ok(50.0));
        assert_eq!(read(Kind::AmdFamily10, "ioctl_read_miscctl", 0xA4, raw(400) | 0x8_0000), Ok(50.0));
        assert!(read(Kind::AmdZen, "ioctl_read_smn", 0x59800, 0).is_err());
    }

    #[test]
    fn a_failed_read_is_an_error() {
        assert_eq!(sensor(Kind::Intel, "ioctl_read_msr", &[]).temperature().unwrap_err(), "The register isn't allowed.");
        assert!(sensor(Kind::IntelCores, "ioctl_read_msr", &[]).temperature().is_err());
    }

    #[test]
    fn the_hottest_core_counts() {
        let calls = Cell::new(0);
        let hottest = hottest_core(&|| {
            calls.set(calls.get() + 1);
            Ok(Some(if calls.get() == 1 { 71.0 } else { 40.0 }))
        });
        assert_eq!(hottest, Ok(Some(71.0)));
        // SAFETY: a plain call.
        assert!(calls.get() >= 1 && calls.get() <= unsafe { GetActiveProcessorCount(0xFFFF) });
    }
}

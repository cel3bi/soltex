//! Nuvoton's NCT67xx fan chips, as Linux documents them (Documentation/hwmon/nct6775.rst and its driver nct6775).
//!
//! Details taken from LibreHardwareMonitor (MPL-2.0, Nct677X.cs and LpcIO.cs), because Linux doesn't cover them: the
//! NCT6796D-R, NCT6796D-S and NCT6701D ids, how many fans each chip has, and the speed registers of the two oldest.

use super::{Chip, Found, Header, KEPT, NOT_RESTORED, SILENT, Setting, base_address, config_word, to_percent, to_raw};
use crate::ports::{Ports, hold};

const DEVICE_SELECT: u8 = 0x07;
const ID: u8 = 0x20;
/// Bit 4 closes the fan part's ports, on the NCT6791D and later.
const PORT_LOCK: u8 = 0x28;
const DEVICE_ENABLE: u8 = 0x30;
const HARDWARE_MONITOR: u8 = 0x0B;

const ADDRESS: u16 = 5;
const DATA: u16 = 6;
const BANK: u8 = 0x4E;
const VENDOR: u16 = 0x5CA3;
/// The mode register's bits for a mode other than manual.
const AUTOMATIC: u8 = 0x70;

struct Registers {
    mode: &'static [u16],
    /// Takes the duty in manual mode.
    duty: &'static [u16],
    /// The duty now, in every mode.
    output: &'static [u16],
    fan: &'static [u16],
    speed: Speed,
    /// Holds the vendor id's low byte; its high byte is 0x80 banks on.
    vendor: u16,
}

#[derive(Clone, Copy)]
enum Speed {
    /// In rpm; anything up to `noise` is a fan that stands still.
    Rpm { noise: u16 },
    /// A 13-bit count of 1.35 MHz ticks.
    Count,
}

const FAN_MODE: &[u16] = &[0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02];
const FAN_DUTY: &[u16] = &[0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09];
const FAN_OUTPUT: &[u16] = &[0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09];
const OLD_FAN: &[u16] = &[0x656, 0x658, 0x65A, 0x65C, 0x65E];

static NCT6106: Registers = Registers {
    mode: &[0x113, 0x123, 0x133],
    duty: &[0x119, 0x129, 0x139],
    output: &[0x04A, 0x04B, 0x04C],
    fan: &[0x020, 0x022, 0x024],
    speed: Speed::Count,
    vendor: 0x0FE,
};
static NCT6771: Registers =
    Registers { mode: FAN_MODE, duty: FAN_DUTY, output: FAN_OUTPUT, fan: OLD_FAN, speed: Speed::Rpm { noise: 20 }, vendor: 0x04F };
static NCT6776: Registers =
    Registers { mode: FAN_MODE, duty: FAN_DUTY, output: FAN_OUTPUT, fan: OLD_FAN, speed: Speed::Rpm { noise: 164 }, vendor: 0x04F };
static NCT6779: Registers = Registers {
    mode: FAN_MODE,
    duty: FAN_DUTY,
    output: FAN_OUTPUT,
    fan: &[0x4C0, 0x4C2, 0x4C4, 0x4C6, 0x4C8, 0x4CA, 0x4CE],
    speed: Speed::Rpm { noise: 0 },
    vendor: 0x04F,
};

struct Model {
    id: u16,
    /// The id bits that tell chips apart; the rest is the revision.
    mask: u16,
    key: &'static str,
    name: &'static str,
    fans: usize,
    controls: usize,
    registers: &'static Registers,
    port_lock: bool,
    /// The vendor id is where Linux documents it.
    has_vendor: bool,
}

const fn model(id: u16, mask: u16, key: &'static str, name: &'static str, fans: usize) -> Model {
    Model { id, mask, key, name, fans, controls: fans, registers: &NCT6779, port_lock: true, has_vendor: true }
}

/// Exact ids come before the family they would also match. The NCT668x chips work differently and are left alone.
static MODELS: [Model; 16] = [
    Model { registers: &NCT6106, port_lock: false, ..model(0xC450, 0xFFF8, "nct610xd", "Nuvoton NCT6102D/NCT6104D/NCT6106D", 3) },
    Model { registers: &NCT6771, port_lock: false, controls: 3, ..model(0xB470, 0xFFF0, "nct6771f", "Nuvoton NCT6771F", 4) },
    Model { registers: &NCT6776, port_lock: false, controls: 3, ..model(0xC330, 0xFFF0, "nct6776f", "Nuvoton NCT6776F", 5) },
    Model { port_lock: false, ..model(0xC560, 0xFFF8, "nct6779d", "Nuvoton NCT6779D", 5) },
    model(0xC800, 0xFFF8, "nct6791d", "Nuvoton NCT6791D", 6),
    model(0xC913, 0xFFFF, "nct6792da", "Nuvoton NCT6792D-A", 6),
    model(0xC910, 0xFFF8, "nct6792d", "Nuvoton NCT6792D", 6),
    model(0xD120, 0xFFF8, "nct6793d", "Nuvoton NCT6793D", 6),
    model(0xD350, 0xFFF8, "nct6795d", "Nuvoton NCT6795D", 6),
    model(0xD420, 0xFFF8, "nct6796d", "Nuvoton NCT6796D", 6),
    model(0xD42A, 0xFFFF, "nct6796dr", "Nuvoton NCT6796D-R", 7),
    model(0xD428, 0xFFF8, "nct6798d", "Nuvoton NCT6798D", 7),
    model(0xD450, 0xFFF8, "nct6797d", "Nuvoton NCT6797D", 7),
    model(0xD801, 0xFFFF, "nct6796ds", "Nuvoton NCT6796D-S", 7),
    Model { has_vendor: false, ..model(0xD806, 0xFFFF, "nct6701d", "Nuvoton NCT6701D", 7) },
    model(0xD800, 0xFFF8, "nct6799d", "Nuvoton NCT6799D", 7),
];

fn known(id: u16) -> Option<&'static Model> {
    MODELS.iter().find(|model| id & model.mask == model.id)
}

/// Where a chip was found, before it takes over its ports.
pub struct Place {
    model: &'static Model,
    base: u16,
}

impl Place {
    pub fn with(self, ports: Box<dyn Ports>) -> Nuvoton {
        Nuvoton { ports, model: self.model, base: self.base }
    }
}

fn enter(ports: &mut dyn Ports) -> Result<(), String> {
    let index = ports.index_port();
    ports.write(index, 0x87)?;
    ports.write(index, 0x87)
}

fn leave(ports: &mut dyn Ports) -> Result<(), String> {
    ports.write(ports.index_port(), 0xAA)
}

pub fn find(ports: &mut dyn Ports) -> Result<Found<Place>, String> {
    enter(ports)?;
    let id = config_word(ports, ID)?;
    let Some(model) = known(id) else {
        if id != 0 && id != 0xFFFF {
            leave(ports)?;
        }
        return Ok(Found::Nothing);
    };
    let base = open(ports, model);
    leave(ports)?;
    let Some(base) = base? else { return Ok(Found::Unusable) };
    Ok(if answers(ports, model, base)? { Found::Chip(Place { model, base }) } else { Found::Unusable })
}

/// The fan part's base address, with its ports open. The chip is in configuration mode.
fn open(ports: &mut dyn Ports, model: &Model) -> Result<Option<u16>, String> {
    ports.config_write(DEVICE_SELECT, HARDWARE_MONITOR)?;
    if ports.config_read(DEVICE_ENABLE)? & 1 == 0 {
        return Ok(None);
    }
    let Some(base) = base_address(ports)? else { return Ok(None) };
    ports.allow_found_ports()?;
    if model.port_lock {
        unlock(ports)?;
    }
    Ok(Some(base))
}

fn unlock(ports: &mut dyn Ports) -> Result<(), String> {
    ports.config_write(DEVICE_SELECT, HARDWARE_MONITOR)?;
    let lock = ports.config_read(PORT_LOCK)?;
    if lock & 0x10 != 0 { ports.config_write(PORT_LOCK, lock & !0x10) } else { Ok(()) }
}

fn select(ports: &mut dyn Ports, base: u16, register: u16) -> Result<(), String> {
    let [bank, register] = register.to_be_bytes();
    ports.write(base + ADDRESS, BANK)?;
    ports.write(base + DATA, bank)?;
    ports.write(base + ADDRESS, register)
}

fn get(ports: &mut dyn Ports, base: u16, register: u16) -> Result<u8, String> {
    select(ports, base, register)?;
    ports.read(base + DATA)
}

fn put(ports: &mut dyn Ports, base: u16, register: u16, value: u8) -> Result<(), String> {
    select(ports, base, register)?;
    ports.write(base + DATA, value)
}

/// A chip that lost its ports reads as all ones, which must never pass for a mode or a speed.
fn answers(ports: &mut dyn Ports, model: &Model, base: u16) -> Result<bool, String> {
    if model.has_vendor {
        let low = model.registers.vendor;
        return Ok(u16::from_be_bytes([get(ports, base, 0x8000 | low)?, get(ports, base, low)?]) == VENDOR);
    }
    // The bank register reads back which bank is selected.
    Ok(get(ports, base, 0x0100 | u16::from(BANK))? == 1 && get(ports, base, u16::from(BANK))? == 0)
}

pub struct Nuvoton {
    ports: Box<dyn Ports>,
    model: &'static Model,
    base: u16,
}

impl Nuvoton {
    /// Runs `work` with the bus held and a chip that answers. Waking the PC can close the fan part's ports again.
    fn with<T>(&mut self, work: impl FnOnce(&mut dyn Ports, u16, &Registers) -> Result<T, String>) -> Result<T, String> {
        let mut held = hold(&mut *self.ports)?;
        let ports = &mut *held;
        if !answers(ports, self.model, self.base)? {
            if !self.model.port_lock {
                return Err(SILENT.into());
            }
            enter(ports)?;
            let unlocked = if known(config_word(ports, ID)?).is_some() { unlock(ports) } else { Err(SILENT.into()) };
            leave(ports)?;
            unlocked?;
            if !answers(ports, self.model, self.base)? {
                return Err(SILENT.into());
            }
        }
        work(ports, self.base, self.model.registers)
    }

    fn controlled(&self, header: usize) -> Result<usize, String> {
        if header < self.model.controls { Ok(header) } else { Err("This header's speed can't be set.".into()) }
    }
}

impl Chip for Nuvoton {
    fn name(&self) -> &'static str {
        self.model.name
    }

    fn key(&self) -> &'static str {
        self.model.key
    }

    fn read(&mut self) -> Result<Vec<Header>, String> {
        let (fans, controls) = (self.model.fans, self.model.controls);
        self.with(|ports, base, registers| {
            let mut headers = Vec::with_capacity(fans);
            for (index, fan) in registers.fan.iter().take(fans).enumerate() {
                let raw = u16::from_be_bytes([get(ports, base, *fan)?, get(ports, base, fan + 1)?]);
                let mut header = Header { rpm: rpm(raw, registers.speed), ..Header::default() };
                if index < controls {
                    header.duty = Some(to_percent(get(ports, base, registers.output[index])?));
                    header.manual = get(ports, base, registers.mode[index])? & AUTOMATIC == 0;
                }
                headers.push(header);
            }
            Ok(headers)
        })
    }

    fn setting(&mut self, header: usize) -> Result<Setting, String> {
        let header = self.controlled(header)?;
        self.with(|ports, base, registers| {
            let (mode, duty) = (get(ports, base, registers.mode[header])?, get(ports, base, registers.duty[header])?);
            Ok(Setting { mode, duty, regulated: true })
        })
    }

    fn is_manual(&self, setting: Setting) -> bool {
        setting.mode & AUTOMATIC == 0
    }

    fn drive(&mut self, header: usize, duty: i32) -> Result<(), String> {
        let header = self.controlled(header)?;
        self.with(|ports, base, registers| {
            // The chip takes a duty only in manual mode, and starts that mode at the duty it had.
            let mode = get(ports, base, registers.mode[header])?;
            if mode & AUTOMATIC != 0 {
                put(ports, base, registers.mode[header], mode & 0x0F)?;
                if get(ports, base, registers.mode[header])? & AUTOMATIC != 0 {
                    return Err(KEPT.into());
                }
            }
            put(ports, base, registers.duty[header], to_raw(duty))
        })
    }

    fn restore(&mut self, header: usize, setting: Setting) -> Result<(), String> {
        let header = self.controlled(header)?;
        let manual = self.is_manual(setting);
        self.with(|ports, base, registers| {
            for _ in 0..3 {
                // In its own modes the chip works out the duty itself.
                if manual {
                    put(ports, base, registers.duty[header], setting.duty)?;
                }
                put(ports, base, registers.mode[header], setting.mode)?;
                if get(ports, base, registers.mode[header])? == setting.mode {
                    return Ok(());
                }
            }
            Err(NOT_RESTORED.into())
        })
    }
}

fn rpm(raw: u16, speed: Speed) -> i32 {
    match speed {
        Speed::Rpm { noise } if raw <= noise || raw == 0xFFFF => 0,
        Speed::Rpm { .. } => raw.into(),
        Speed::Count => {
            // The high byte, then the low five bits.
            let count = i32::from(((raw >> 8) << 5) | (raw & 0x1F));
            if count == 0 || count == 0x1FFF { 0 } else { 1_350_000 / count }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fakes::{FakeNuvoton, Shared, detected};
    use super::*;

    /// An NCT6798D at 290 whose first header is on the BIOS curve (mode 4), its second on another one with a tolerance,
    /// and its third fixed at 60% by the BIOS.
    fn chip() -> (Box<dyn Chip>, Shared<FakeNuvoton>) {
        let shared = Shared::new(FakeNuvoton::new(0xD42B, 0x290));
        {
            let mut fake = shared.lock();
            for (register, value) in
                [(0x102, 0x40), (0x202, 0x13), (0x302, 0x05), (0x802, 0x40), (0x902, 0x40), (0xA02, 0x40), (0xB02, 0x40)]
            {
                fake.registers.insert(register, value);
            }
            for (register, value) in [(0x001, 89), (0x003, 102), (0x011, 153), (0x013, 64), (0x309, 153), (0xA09, 128), (0xB09, 255)] {
                fake.registers.insert(register, value);
            }
            for (register, rpm) in [(0x4C0, 1020u16), (0x4C2, 760), (0x4CE, 2210)] {
                let [high, low] = rpm.to_be_bytes();
                fake.registers.insert(register, high);
                fake.registers.insert(register + 1, low);
            }
        }
        let chip = detected(&shared).expect("The chip wasn't found.");
        shared.lock().writes.clear();
        (chip, shared)
    }

    #[test]
    fn it_is_found_and_its_ports_are_opened() {
        let shared = Shared::new(FakeNuvoton::new(0xD42B, 0x290));
        shared.lock().lock_register = 0x11;
        let chip = detected(&shared).unwrap();
        assert_eq!((chip.name(), chip.key()), ("Nuvoton NCT6798D", "nct6798d"));
        let fake = shared.lock();
        assert_eq!(fake.lock_register, 0x01, "only the lock's own bit changes");
        assert!(!fake.configuring && !fake.held);
        assert!(fake.writes.is_empty(), "looking changed {:?}", fake.writes);
    }

    #[test]
    fn revisions_and_relatives_are_told_apart() {
        for (id, key) in [
            (0xC452, Some("nct610xd")),
            (0xB472, Some("nct6771f")),
            (0xC333, Some("nct6776f")),
            (0xC562, Some("nct6779d")),
            (0xC803, Some("nct6791d")),
            (0xC911, Some("nct6792d")),
            (0xC913, Some("nct6792da")),
            (0xD121, Some("nct6793d")),
            (0xD352, Some("nct6795d")),
            (0xD423, Some("nct6796d")),
            (0xD42A, Some("nct6796dr")),
            (0xD42B, Some("nct6798d")),
            (0xD451, Some("nct6797d")),
            (0xD801, Some("nct6796ds")),
            (0xD802, Some("nct6799d")),
            (0xD806, Some("nct6701d")),
            (0xD592, None),
            (0xC732, None),
            (0xD441, None),
            (0x0000, None),
            (0xFFFF, None),
        ] {
            assert_eq!(known(id).map(|model| model.key), key, "{id:04X}");
        }
        assert!(MODELS.iter().all(|m| m.fans <= m.registers.fan.len() && m.controls <= m.registers.mode.len()));
    }

    #[test]
    fn speeds_and_duties_are_read_without_changing_anything() {
        let (mut chip, shared) = chip();
        let headers = chip.read().unwrap();
        assert_eq!(headers.len(), 7);
        assert_eq!(headers[0], Header { rpm: 1020, duty: Some(35), manual: false });
        assert_eq!(headers[1], Header { rpm: 760, duty: Some(40), manual: false });
        assert_eq!(headers[2], Header { rpm: 0, duty: Some(60), manual: true });
        assert_eq!(headers[6], Header { rpm: 2210, duty: Some(100), manual: false });
        assert!(shared.lock().writes.is_empty());
    }

    #[test]
    fn a_header_goes_to_manual_mode_before_its_duty_and_back_to_the_exact_mode() {
        let (mut chip, shared) = chip();
        let before = shared.lock().registers.clone();
        let original = chip.setting(1).unwrap();
        assert_eq!((original.mode, chip.is_manual(original)), (0x13, false));
        chip.drive(1, 30).unwrap();
        chip.drive(1, 45).unwrap();
        // Manual mode keeps the low bits (the tolerance), and is set only once.
        assert_eq!(shared.lock().writes, [(0x202, 0x03), (0x209, 77), (0x209, 115)]);
        assert_eq!(chip.read().unwrap()[1], Header { rpm: 760, duty: Some(45), manual: true });
        shared.lock().writes.clear();
        chip.restore(1, original).unwrap();
        // Only the mode: its duty register belongs to the chip again.
        assert_eq!(shared.lock().writes, [(0x202, 0x13)]);
        let mut after = shared.lock().registers.clone();
        for register in [0x003, 0x209] {
            after.insert(register, before.get(&register).copied().unwrap_or_default()); // what the chip works out itself
        }
        after.retain(|_, value| *value != 0);
        assert!(after.iter().eq(before.iter().filter(|(_, value)| **value != 0)), "Something else changed.");
    }

    #[test]
    fn a_header_the_bios_holds_at_a_fixed_duty_gets_that_duty_back_first() {
        let (mut chip, shared) = chip();
        let original = chip.setting(2).unwrap();
        assert_eq!(original, Setting { mode: 0x05, duty: 153, regulated: true });
        chip.drive(2, 25).unwrap();
        assert_eq!(shared.lock().writes, [(0x309, 64)], "it is in manual mode already");
        shared.lock().writes.clear();
        chip.restore(2, original).unwrap();
        assert_eq!(shared.lock().writes, [(0x309, 153), (0x302, 0x05)]);
    }

    #[test]
    fn a_chip_that_will_not_switch_is_reported() {
        let (mut chip, shared) = chip();
        let original = chip.setting(0).unwrap();
        shared.lock().stuck = Some(0x102);
        assert_eq!(chip.drive(0, 50).unwrap_err(), KEPT);
        assert_eq!(shared.lock().writes, [(0x102, 0x00)], "a duty was written without manual mode");
        shared.lock().stuck = None;
        chip.drive(0, 50).unwrap();
        shared.lock().stuck = Some(0x102);
        shared.lock().writes.clear();
        assert_eq!(chip.restore(0, original).unwrap_err(), NOT_RESTORED);
        assert_eq!(shared.lock().writes, [(0x102, 0x40); 3]);
        shared.lock().stuck = None;
        chip.restore(0, original).unwrap();
        assert_eq!(shared.lock().registers[&0x102], 0x40);
    }

    #[test]
    fn ports_that_closed_during_sleep_are_opened_again() {
        let (mut chip, shared) = chip();
        shared.lock().lock_register = 0x10;
        assert_eq!(chip.read().unwrap()[0].rpm, 1020);
        assert_eq!(shared.lock().lock_register, 0);
        assert!(!shared.lock().configuring);
    }

    #[test]
    fn a_chip_that_stopped_answering_is_never_written_to() {
        let (mut chip, shared) = chip();
        shared.lock().gone = true;
        assert_eq!(chip.read().unwrap_err(), SILENT);
        assert_eq!(chip.setting(0).unwrap_err(), SILENT);
        assert_eq!(chip.drive(0, 50).unwrap_err(), SILENT);
        shared.lock().gone = false;
        assert!(shared.lock().writes.is_empty());
        assert!(chip.read().is_ok());
    }

    #[test]
    fn a_busy_bus_is_an_error_and_never_zeros() {
        let (mut chip, shared) = chip();
        shared.lock().busy = true;
        assert!(chip.read().is_err() && chip.drive(0, 50).is_err());
        shared.lock().busy = false;
        assert!(shared.lock().writes.is_empty() && !shared.lock().held);
    }

    #[test]
    fn a_fan_part_that_is_off_or_nowhere_is_left_alone() {
        for (enabled, base) in [(false, 0x290), (true, 0x000), (true, 0xFFF8), (true, 0x050)] {
            let shared = Shared::new(FakeNuvoton::new(0xD42B, base));
            shared.lock().enabled = enabled;
            assert!(detected(&shared).is_none(), "enabled {enabled}, at {base:X}");
            assert!(!shared.lock().configuring);
        }
        // Firmware may leave low bits set in the address.
        let shared = Shared::new(FakeNuvoton::new(0xD802, 0x290));
        shared.lock().reported_base = 0x297;
        assert_eq!(detected(&shared).unwrap().key(), "nct6799d");
    }

    #[test]
    fn older_chips_have_their_own_registers() {
        let shared = Shared::new(FakeNuvoton::new(0xC452, 0x290));
        for (register, value) in [(0x020, 0x54), (0x021, 0x0C), (0x04A, 128), (0x113, 0x40), (0x022, 0xFF), (0x023, 0x1F)] {
            shared.lock().registers.insert(register, value);
        }
        let mut chip = detected(&shared).unwrap();
        // 0x54 and five bits of 0x0C count 2700 ticks.
        assert_eq!(
            chip.read().unwrap()[..2],
            [Header { rpm: 500, duty: Some(50), manual: false }, Header { duty: Some(0), manual: true, rpm: 0 }]
        );
        shared.lock().writes.clear();
        chip.drive(0, 40).unwrap();
        assert_eq!(shared.lock().writes, [(0x113, 0x00), (0x119, 102)]);

        let shared = Shared::new(FakeNuvoton::new(0xC333, 0x290));
        for (register, value) in [(0x656, 0x04), (0x657, 0x1A), (0x659, 0x60)] {
            shared.lock().registers.insert(register, value);
        }
        let headers = detected(&shared).unwrap().read().unwrap();
        assert_eq!((headers.len(), headers[0].rpm, headers[1].rpm), (5, 1050, 0));
        assert_eq!((headers[2].duty.is_some(), headers[3].duty), (true, None));
        assert!(detected(&shared).unwrap().drive(3, 50).is_err(), "it has no control for this header");
    }
}

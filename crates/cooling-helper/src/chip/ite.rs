//! ITE's IT86xx and IT87xx fan chips, as Linux documents them (Documentation/hwmon/it87.rst and its driver it87).
//!
//! Details taken from LibreHardwareMonitor (MPL-2.0, IT87XX.cs), because Linux doesn't cover them: the IT8688E and
//! IT8696E, how many fans each chip has, that the address register reads back, and the IT8689E's manual mode.

use super::{Chip, Found, Header, KEPT, NOT_RESTORED, SILENT, Setting, base_address, config_word, to_percent, to_raw};
use crate::ports::{Ports, hold};

const CONFIGURE: u8 = 0x02;
const DEVICE_SELECT: u8 = 0x07;
const ID: u8 = 0x20;
const DEVICE_ENABLE: u8 = 0x30;
const ENVIRONMENT_CONTROLLER: u8 = 0x04;

const ADDRESS: u16 = 5;
const DATA: u16 = 6;

const CONFIGURATION: u8 = 0x00;
const BANK: u8 = 0x06;
/// Which of the first three headers are regulated instead of only turned on and off.
const REGULATED: u8 = 0x13;
const FAN_CONTROL: u8 = 0x14;
const VENDOR: u8 = 0x58;
const DUTY: [u8; 6] = [0x63, 0x6B, 0x73, 0x7B, 0xA3, 0xAB];
const FAN_LOW: [u8; 6] = [0x0D, 0x0E, 0x0F, 0x80, 0x82, 0x4C];
const FAN_HIGH: [u8; 6] = [0x18, 0x19, 0x1A, 0x81, 0x83, 0x4D];
/// The mode register's bit for the chip's own curve.
const AUTOMATIC: u8 = 0x80;

struct Model {
    id: u16,
    key: &'static str,
    name: &'static str,
    fans: usize,
    controls: &'static [usize],
    mode: [u8; 6],
    /// Has more than one bank of registers.
    banks: bool,
    /// Has the `REGULATED` register.
    switches: bool,
    /// Is in configuration mode from the start and has to stay in it, or the board stops working properly.
    stays_open: bool,
}

const fn model(id: u16, key: &'static str, name: &'static str, fans: usize, controls: &'static [usize]) -> Model {
    let mode = [0x15, 0x16, 0x17, 0x7F, 0xA7, 0xAF];
    Model { id, key, name, fans, controls, mode, banks: false, switches: true, stays_open: false }
}

static MODELS: [Model; 14] = [
    Model { mode: [0x15, 0x16, 0x17, 0x1E, 0x1F, 0x92], switches: false, ..model(0x8613, "it8613e", "ITE IT8613E", 5, &[1, 2, 4]) },
    model(0x8620, "it8620e", "ITE IT8620E", 5, &[0, 1, 2, 3, 4]),
    model(0x8628, "it8628e", "ITE IT8628E", 6, &[0, 1, 2, 3, 4, 5]),
    Model { banks: true, ..model(0x8686, "it8686e", "ITE IT8686E", 6, &[0, 1, 2, 3, 4]) },
    Model { banks: true, ..model(0x8688, "it8688e", "ITE IT8688E", 6, &[0, 1, 2, 3, 4]) },
    Model { banks: true, ..model(0x8689, "it8689e", "ITE IT8689E", 6, &[0, 1, 2, 3, 4, 5]) },
    Model { banks: true, ..model(0x8696, "it8696e", "ITE IT8696E", 6, &[0, 1, 2, 3, 4, 5]) },
    model(0x8721, "it8721f", "ITE IT8721F", 5, &[0, 1, 2]),
    model(0x8728, "it8728f", "ITE IT8728F", 5, &[0, 1, 2]),
    model(0x8771, "it8771e", "ITE IT8771E", 5, &[0, 1, 2]),
    model(0x8772, "it8772e", "ITE IT8772E", 5, &[0, 1, 2]),
    Model { stays_open: true, ..model(0x8790, "it8790e", "ITE IT8790E", 3, &[0, 1, 2]) },
    Model { stays_open: true, ..model(0x8733, "it8792e", "ITE IT8791E/IT8792E/IT8795E", 3, &[0, 1, 2]) },
    Model { stays_open: true, ..model(0x8695, "it87952e", "ITE IT87952E", 3, &[0, 1, 2]) },
];

fn known(id: u16) -> Option<&'static Model> {
    MODELS.iter().find(|model| model.id == id)
}

/// Where a chip was found, before it takes over its ports.
pub struct Place {
    model: &'static Model,
    base: u16,
    /// The board drives its fans the way the duties here mean.
    safe: bool,
}

impl Place {
    pub fn with(self, ports: Box<dyn Ports>) -> Ite {
        Ite { ports, model: self.model, base: self.base, safe: self.safe }
    }
}

pub fn find(ports: &mut dyn Ports) -> Result<Found<Place>, String> {
    let index = ports.index_port();
    // A second chip (at 4E) is often left open by the board, and must not be entered again or closed.
    let second = index == 0x4E;
    if !second || known(config_word(ports, ID)?).is_none() {
        for key in [0x87, 0x01, 0x55, if second { 0xAA } else { 0x55 }] {
            ports.write(index, key)?;
        }
    }
    let id = config_word(ports, ID)?;
    let model = known(id);
    let base = model.map_or(Ok(None), |_| open(ports));
    if !second && matches!(id >> 8, 0x85..=0x87) && !model.is_some_and(|model| model.stays_open) {
        ports.config_write(CONFIGURE, 0x02)?;
    }
    let Some(model) = model else { return Ok(Found::Nothing) };
    let Some(base) = base? else { return Ok(Found::Unusable) };
    if !answers(ports, model, base)? || get(ports, model, base, CONFIGURATION)? & 0x10 == 0 {
        return Ok(Found::Unusable);
    }
    // All fans off and duties inverted: a BIOS that never set the chip up. Setting a duty could stop a fan.
    let safe = get(ports, model, base, FAN_CONTROL)? & 0x87 != 0;
    Ok(Found::Chip(Place { model, base, safe }))
}

/// The fan part's base address, with its ports open. The chip is in configuration mode.
fn open(ports: &mut dyn Ports) -> Result<Option<u16>, String> {
    ports.config_write(DEVICE_SELECT, ENVIRONMENT_CONTROLLER)?;
    if ports.config_read(DEVICE_ENABLE)? & 1 == 0 {
        return Ok(None);
    }
    let Some(base) = base_address(ports)? else { return Ok(None) };
    ports.allow_found_ports()?;
    Ok(Some(base))
}

fn select(ports: &mut dyn Ports, model: &Model, base: u16, register: u8) -> Result<(), String> {
    ports.write(base + ADDRESS, register)?;
    // The IT8688E doesn't read back the register that was chosen.
    if model.id != 0x8688 && ports.read(base + ADDRESS)? != register {
        return Err(SILENT.into());
    }
    Ok(())
}

fn get(ports: &mut dyn Ports, model: &Model, base: u16, register: u8) -> Result<u8, String> {
    select(ports, model, base, register)?;
    ports.read(base + DATA)
}

fn put(ports: &mut dyn Ports, model: &Model, base: u16, register: u8, value: u8) -> Result<(), String> {
    select(ports, model, base, register)?;
    ports.write(base + DATA, value)
}

fn answers(ports: &mut dyn Ports, model: &Model, base: u16) -> Result<bool, String> {
    Ok(matches!(get(ports, model, base, VENDOR)?, 0x90 | 0x7F))
}

pub struct Ite {
    ports: Box<dyn Ports>,
    model: &'static Model,
    base: u16,
    safe: bool,
}

/// The chip while the bus is held and its first bank is selected.
struct Open<'a> {
    ports: &'a mut dyn Ports,
    model: &'static Model,
    base: u16,
}

impl Open<'_> {
    fn get(&mut self, register: u8) -> Result<u8, String> {
        get(self.ports, self.model, self.base, register)
    }

    fn put(&mut self, register: u8, value: u8) -> Result<(), String> {
        put(self.ports, self.model, self.base, register, value)
    }

    fn regulated(&mut self, header: usize) -> Result<bool, String> {
        Ok(!self.switches(header) || self.get(REGULATED)? & (1 << header) != 0)
    }

    fn switches(&self, header: usize) -> bool {
        self.model.switches && header < 3
    }

    fn regulate(&mut self, header: usize, on: bool) -> Result<(), String> {
        if self.regulated(header)? == on {
            return Ok(());
        }
        let now = self.get(REGULATED)?;
        self.put(REGULATED, now ^ (1 << header))
    }
}

impl Ite {
    /// Runs `work` with the bus held and a chip that answers, on its first bank.
    fn with<T>(&mut self, work: impl FnOnce(&mut Open) -> Result<T, String>) -> Result<T, String> {
        let mut held = hold(&mut *self.ports)?;
        if !answers(&mut *held, self.model, self.base)? {
            return Err(SILENT.into());
        }
        let mut open = Open { ports: &mut *held, model: self.model, base: self.base };
        let bank = if self.model.banks { open.get(BANK)? } else { 0 };
        if bank & 0x60 == 0 {
            return work(&mut open);
        }
        open.put(BANK, bank & !0x60)?;
        let result = work(&mut open);
        let back = open.put(BANK, bank);
        result.and_then(|value| back.map(|()| value))
    }

    fn controlled(&self, header: usize) -> Result<usize, String> {
        if self.safe && self.model.controls.contains(&header) { Ok(header) } else { Err("This header's speed can't be set.".into()) }
    }
}

impl Chip for Ite {
    fn name(&self) -> &'static str {
        self.model.name
    }

    fn key(&self) -> &'static str {
        self.model.key
    }

    fn read(&mut self) -> Result<Vec<Header>, String> {
        let (model, safe) = (self.model, self.safe);
        self.with(|chip| {
            let mut headers = Vec::with_capacity(model.fans);
            for index in 0..model.fans {
                let count = u16::from_be_bytes([chip.get(FAN_HIGH[index])?, chip.get(FAN_LOW[index])?]);
                let mut header = Header { rpm: rpm(count), ..Header::default() };
                if safe && model.controls.contains(&index) {
                    header.duty = Some(to_percent(chip.get(DUTY[index])?));
                    header.manual = chip.get(model.mode[index])? & AUTOMATIC == 0 && chip.regulated(index)?;
                }
                headers.push(header);
            }
            Ok(headers)
        })
    }

    fn setting(&mut self, header: usize) -> Result<Setting, String> {
        let (header, mode) = (self.controlled(header)?, self.model.mode);
        self.with(|chip| Ok(Setting { mode: chip.get(mode[header])?, duty: chip.get(DUTY[header])?, regulated: chip.regulated(header)? }))
    }

    fn is_manual(&self, setting: Setting) -> bool {
        setting.mode & AUTOMATIC == 0
    }

    fn drive(&mut self, header: usize, duty: i32) -> Result<(), String> {
        let (header, model) = (self.controlled(header)?, self.model);
        self.with(|chip| {
            let mode = chip.get(model.mode[header])?;
            let manual = if model.id == 0x8689 { 0x7F } else { mode & !AUTOMATIC };
            if mode != manual {
                chip.put(model.mode[header], manual)?;
                if chip.get(model.mode[header])? & AUTOMATIC != 0 {
                    return Err(KEPT.into());
                }
            }
            chip.put(DUTY[header], to_raw(duty))?;
            // Last, so a header that was only on or off is regulated from a duty that is already right.
            chip.regulate(header, true)
        })
    }

    fn restore(&mut self, header: usize, setting: Setting) -> Result<(), String> {
        let (header, model) = (self.controlled(header)?, self.model);
        let manual = self.is_manual(setting);
        self.with(|chip| {
            for _ in 0..3 {
                // On its own curve the chip works out the duty itself.
                if manual {
                    chip.put(DUTY[header], setting.duty)?;
                }
                chip.put(model.mode[header], setting.mode)?;
                chip.regulate(header, setting.regulated)?;
                if chip.get(model.mode[header])? == setting.mode && chip.regulated(header)? == setting.regulated {
                    return Ok(());
                }
            }
            Err(NOT_RESTORED.into())
        })
    }
}

/// The count is of 1.35 MHz ticks in half a turn.
fn rpm(count: u16) -> i32 {
    if count == 0 || count == 0xFFFF { 0 } else { 1_350_000 / (i32::from(count) * 2) }
}

#[cfg(test)]
mod tests {
    use super::super::fakes::{FakeIte, Shared, detected};
    use super::*;

    /// Its first header is only on or off, its second on the BIOS curve, its third fixed at 60%.
    fn chip(id: u16) -> (Box<dyn Chip>, Shared<FakeIte>) {
        let shared = Shared::new(FakeIte::new(id, 0x2E, 0xA40));
        {
            let mut fake = shared.lock();
            for (register, value) in [(0x13, 0x76), (0x15, 0x02), (0x16, 0x82), (0x17, 0x01), (0x73, 153), (0x6B, 102)] {
                fake.registers.insert(register, value);
            }
            for (register, value) in [(0x19, 0x02), (0x0E, 0xA3), (0x1A, 0xFF), (0x0F, 0xFF)] {
                fake.registers.insert(register, value);
            }
        }
        let chip = detected(&shared).expect("The chip wasn't found.");
        shared.lock().writes.clear();
        (chip, shared)
    }

    #[test]
    fn every_model_is_found_under_its_name() {
        for model in &MODELS {
            let shared = Shared::new(FakeIte::new(model.id, 0x2E, 0xA40));
            let chip = detected(&shared).unwrap();
            assert_eq!((chip.name(), chip.key()), (model.name, model.key));
            assert_eq!(shared.lock().configuring, model.stays_open, "{}", model.name);
            assert!(shared.lock().writes.is_empty(), "looking changed {:?}", shared.lock().writes);
        }
        assert!(detected(&Shared::new(FakeIte::new(0x8712, 0x2E, 0xA40))).is_none());
    }

    #[test]
    fn a_second_chip_the_board_left_open_stays_open() {
        let shared = Shared::new(FakeIte::new(0x8733, 0x4E, 0xA60));
        shared.lock().configuring = true;
        assert_eq!(detected(&shared).unwrap().key(), "it8792e");
        assert!(shared.lock().configuring && !shared.lock().entered);
    }

    #[test]
    fn a_header_is_taken_mode_first_and_put_back_exactly() {
        let (mut chip, shared) = chip(0x8628);
        assert_eq!(chip.read().unwrap()[1], Header { rpm: 1000, duty: Some(40), manual: false });
        let original = chip.setting(1).unwrap();
        assert_eq!(original, Setting { mode: 0x82, duty: 102, regulated: true });
        chip.drive(1, 30).unwrap();
        chip.drive(1, 100).unwrap();
        // Which sensor the header follows (the low bits) is kept.
        assert_eq!(shared.lock().writes, [(0x16, 0x02), (0x6B, 77), (0x6B, 255)]);
        assert!(chip.read().unwrap()[1].manual);
        shared.lock().writes.clear();
        chip.restore(1, original).unwrap();
        assert_eq!(shared.lock().writes, [(0x16, 0x82)]);
    }

    #[test]
    fn a_header_that_was_only_on_or_off_is_regulated_last_and_set_back() {
        let (mut chip, shared) = chip(0x8628);
        let original = chip.setting(0).unwrap();
        assert!(!original.regulated && !chip.read().unwrap()[0].manual);
        chip.drive(0, 50).unwrap();
        assert_eq!(shared.lock().writes, [(0x63, 128), (0x13, 0x77)]);
        shared.lock().writes.clear();
        chip.restore(0, original).unwrap();
        assert_eq!(shared.lock().writes, [(0x63, original.duty), (0x15, 0x02), (0x13, 0x76)]);
    }

    #[test]
    fn a_header_the_bios_holds_at_a_fixed_duty_gets_that_duty_back_first() {
        let (mut chip, shared) = chip(0x8628);
        let original = chip.setting(2).unwrap();
        assert_eq!(chip.read().unwrap()[2], Header { rpm: 0, duty: Some(60), manual: true });
        chip.drive(2, 25).unwrap();
        chip.restore(2, original).unwrap();
        assert_eq!(shared.lock().writes, [(0x73, 64), (0x73, 153), (0x17, 0x01)]);
    }

    #[test]
    fn models_differ_where_they_are_known_to() {
        let (mut newest, shared) = chip(0x8689);
        newest.drive(1, 50).unwrap();
        newest.drive(1, 60).unwrap();
        assert_eq!(shared.lock().writes, [(0x16, 0x7F), (0x6B, 128), (0x6B, 153)]);
        // The IT8613E has no on/off mode, and its fifth header's mode is elsewhere.
        let (mut small, shared) = chip(0x8613);
        small.drive(4, 50).unwrap();
        assert_eq!(shared.lock().writes, [(0xA3, 128)]);
        assert!(small.drive(0, 50).is_err());
        shared.lock().writes.clear();
        shared.lock().registers.insert(0x1F, 0x85);
        small.drive(4, 50).unwrap();
        assert_eq!(shared.lock().writes, [(0x1F, 0x05), (0xA3, 128)]);
    }

    #[test]
    fn another_bank_is_put_back() {
        let (mut chip, shared) = chip(0x8688);
        shared.lock().registers.insert(0x06, 0x25);
        chip.drive(1, 50).unwrap();
        assert_eq!(shared.lock().writes, [(0x06, 0x05), (0x16, 0x02), (0x6B, 128), (0x06, 0x25)]);
    }

    #[test]
    fn a_board_that_never_set_its_chip_up_is_only_read() {
        let shared = Shared::new(FakeIte::new(0x8728, 0x2E, 0xA40));
        shared.lock().registers.insert(0x14, 0x40);
        let mut chip = detected(&shared).unwrap();
        shared.lock().writes.clear();
        assert!(chip.read().unwrap().iter().all(|header| header.duty.is_none()));
        assert!(chip.drive(0, 50).is_err() && chip.setting(0).is_err());
        assert!(shared.lock().writes.is_empty());
    }

    #[test]
    fn a_silent_or_stubborn_chip_is_an_error() {
        let (mut chip, shared) = chip(0x8628);
        shared.lock().gone = true;
        assert_eq!(chip.read().unwrap_err(), SILENT);
        assert_eq!(chip.drive(1, 50).unwrap_err(), SILENT);
        shared.lock().gone = false;
        assert!(shared.lock().writes.is_empty());
        shared.lock().stuck = Some(0x16);
        assert_eq!(chip.drive(1, 50).unwrap_err(), KEPT);
        assert_eq!(shared.lock().writes, [(0x16, 0x02)], "a duty was written without manual mode");
    }
}

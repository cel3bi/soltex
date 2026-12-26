//! Fan chips down to their ports: configuration mode, address decoding, banks and registers that ignore writes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{Chip, detect};
use crate::ports::Ports;

/// A fake the test and the code under test both reach.
pub struct Shared<T>(Arc<Mutex<T>>);

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Shared<T> {
    pub fn new(fake: T) -> Self {
        Self(Arc::new(Mutex::new(fake)))
    }
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Ports> Ports for Shared<T> {
    fn acquire(&mut self) -> Result<(), String> {
        self.lock().acquire()
    }
    fn release(&mut self) {
        self.lock().release();
    }
    fn index_port(&self) -> u16 {
        self.lock().index_port()
    }
    fn config_read(&mut self, register: u8) -> Result<u8, String> {
        self.lock().config_read(register)
    }
    fn config_write(&mut self, register: u8, value: u8) -> Result<(), String> {
        self.lock().config_write(register, value)
    }
    fn allow_found_ports(&mut self) -> Result<(), String> {
        self.lock().allow_found_ports()
    }
    fn read(&mut self, port: u16) -> Result<u8, String> {
        self.lock().read(port)
    }
    fn write(&mut self, port: u16, value: u8) -> Result<(), String> {
        self.lock().write(port, value)
    }
}

pub fn detected<T: Ports + 'static>(shared: &Shared<T>) -> Option<Box<dyn Chip>> {
    detect(Box::new(shared.clone())).unwrap()
}

/// A place where nothing answers.
pub struct Empty(pub u16);

impl Ports for Empty {
    fn acquire(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn release(&mut self) {}
    fn index_port(&self) -> u16 {
        self.0
    }
    fn config_read(&mut self, _: u8) -> Result<u8, String> {
        Ok(0xFF)
    }
    fn config_write(&mut self, _: u8, _: u8) -> Result<(), String> {
        Ok(())
    }
    fn allow_found_ports(&mut self) -> Result<(), String> {
        Err("There is no chip.".into())
    }
    fn read(&mut self, _: u16) -> Result<u8, String> {
        Err("The port isn't allowed.".into())
    }
    fn write(&mut self, port: u16, _: u8) -> Result<(), String> {
        if port == self.0 { Ok(()) } else { Err("The port isn't allowed.".into()) }
    }
}

const NCT_MODES: [u16; 10] = [0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02, 0x113, 0x123, 0x133];
const NCT_DUTIES: [u16; 10] = [0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09, 0x119, 0x129, 0x139];
const NCT_OUTPUTS: [u16; 10] = [0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09, 0x04A, 0x04B, 0x04C];

/// A Nuvoton chip at 2E.
pub struct FakeNuvoton {
    id: u16,
    base: u16,
    /// What its address register says.
    pub reported_base: u16,
    pub enabled: bool,
    /// Configuration register 28; with bit 4 set the fan part's ports are closed.
    pub lock_register: u8,
    pub configuring: bool,
    pub held: bool,
    pub busy: bool,
    pub gone: bool,
    /// A register that ignores writes.
    pub stuck: Option<u16>,
    pub registers: BTreeMap<u16, u8>,
    /// Every write to the fan part, in order. Choosing a bank or a register isn't one.
    pub writes: Vec<(u16, u8)>,
    key: bool,
    device: u8,
    allowed: bool,
    address: u8,
    bank: u8,
}

impl FakeNuvoton {
    pub fn new(id: u16, base: u16) -> Self {
        Self {
            id,
            base,
            reported_base: base,
            enabled: true,
            lock_register: 0,
            configuring: false,
            held: false,
            busy: false,
            gone: false,
            stuck: None,
            registers: BTreeMap::from([(0x804F, 0x5C), (0x004F, 0xA3), (0x80FE, 0x5C), (0x00FE, 0xA3)]),
            writes: Vec::new(),
            key: false,
            device: 0,
            allowed: false,
            address: 0,
            bank: 0,
        }
    }

    fn open(&self) -> bool {
        !self.gone && self.lock_register & 0x10 == 0
    }
}

impl Ports for FakeNuvoton {
    fn acquire(&mut self) -> Result<(), String> {
        assert!(!self.held, "The bus was taken twice.");
        if self.busy {
            return Err("Another monitoring program is keeping the hardware busy.".into());
        }
        self.held = true;
        Ok(())
    }

    fn release(&mut self) {
        assert!(self.held && !self.configuring, "The chip was left in configuration mode.");
        self.held = false;
    }

    fn index_port(&self) -> u16 {
        0x2E
    }

    fn config_read(&mut self, register: u8) -> Result<u8, String> {
        assert!(self.held);
        if !self.configuring {
            return Ok(0xFF);
        }
        let ([id, revision], [high, low]) = (self.id.to_be_bytes(), self.reported_base.to_be_bytes());
        Ok(match (register, self.device) {
            (0x07, device) => device,
            (0x20, _) => id,
            (0x21, _) => revision,
            (0x28, _) => self.lock_register,
            (0x30, 0x0B) => self.enabled.into(),
            (0x60, 0x0B) => high,
            (0x61, 0x0B) => low,
            _ => 0,
        })
    }

    fn config_write(&mut self, register: u8, value: u8) -> Result<(), String> {
        assert!(self.held);
        match register {
            _ if !self.configuring => {}
            0x07 => self.device = value,
            0x28 => self.lock_register = value,
            _ => panic!("Configuration register {register:02X} was changed."),
        }
        Ok(())
    }

    fn allow_found_ports(&mut self) -> Result<(), String> {
        assert!(self.held && self.configuring);
        (self.allowed, self.device) = (true, 0xFE);
        Ok(())
    }

    fn read(&mut self, port: u16) -> Result<u8, String> {
        assert!(self.held);
        if !self.allowed || port != self.base + 6 {
            return Err("The port isn't allowed.".into());
        }
        Ok(match self.address {
            _ if !self.open() => 0xFF,
            0x4E => self.bank,
            address => self.registers.get(&u16::from_be_bytes([self.bank, address])).copied().unwrap_or_default(),
        })
    }

    fn write(&mut self, port: u16, value: u8) -> Result<(), String> {
        assert!(self.held);
        if port == 0x2E {
            let twice = std::mem::replace(&mut self.key, value == 0x87) && value == 0x87;
            self.configuring = if self.configuring { value != 0xAA } else { twice && !self.gone };
            return Ok(());
        }
        if !self.allowed || !(self.base + 5..=self.base + 6).contains(&port) {
            return Err("The port isn't allowed.".into());
        }
        if !self.open() {
            return Ok(());
        }
        if port == self.base + 5 {
            self.address = value;
        } else if self.address == 0x4E {
            self.bank = value;
        } else {
            let register = u16::from_be_bytes([self.bank, self.address]);
            self.writes.push((register, value));
            if self.stuck == Some(register) {
                return Ok(());
            }
            if let Some(header) = NCT_DUTIES.iter().position(|duty| *duty == register) {
                // The chip takes a duty only in manual mode.
                if self.registers.get(&NCT_MODES[header]).copied().unwrap_or_default() & 0x70 != 0 {
                    return Ok(());
                }
                self.registers.insert(NCT_OUTPUTS[header], value);
            }
            self.registers.insert(register, value);
        }
        Ok(())
    }
}

/// An ITE chip.
pub struct FakeIte {
    id: u16,
    index: u16,
    base: u16,
    pub configuring: bool,
    /// Its entry keys were sent.
    pub entered: bool,
    pub gone: bool,
    pub stuck: Option<u8>,
    pub registers: BTreeMap<u8, u8>,
    pub writes: Vec<(u8, u8)>,
    keys: Vec<u8>,
    device: u8,
    allowed: bool,
    held: bool,
    address: u8,
}

impl FakeIte {
    pub fn new(id: u16, index: u16, base: u16) -> Self {
        Self {
            id,
            index,
            base,
            configuring: false,
            entered: false,
            gone: false,
            stuck: None,
            registers: BTreeMap::from([(0x58, 0x90), (0x00, 0x13), (0x13, 0x77), (0x14, 0xC7)]),
            writes: Vec::new(),
            keys: Vec::new(),
            device: 0,
            allowed: false,
            held: false,
            address: 0,
        }
    }

    fn mode_of(&self, duty: u8) -> Option<u8> {
        let header = [0x63, 0x6B, 0x73, 0x7B, 0xA3, 0xAB].iter().position(|register| *register == duty)?;
        let small = self.id == 0x8613;
        Some(if small { [0x15, 0x16, 0x17, 0x1E, 0x1F, 0x92] } else { [0x15, 0x16, 0x17, 0x7F, 0xA7, 0xAF] }[header])
    }
}

impl Ports for FakeIte {
    fn acquire(&mut self) -> Result<(), String> {
        assert!(!self.held, "The bus was taken twice.");
        self.held = true;
        Ok(())
    }

    fn release(&mut self) {
        assert!(self.held);
        self.held = false;
    }

    fn index_port(&self) -> u16 {
        self.index
    }

    fn config_read(&mut self, register: u8) -> Result<u8, String> {
        assert!(self.held);
        if !self.configuring {
            return Ok(0xFF);
        }
        let ([id, low_id], [high, low]) = (self.id.to_be_bytes(), self.base.to_be_bytes());
        Ok(match (register, self.device) {
            (0x07, device) => device,
            (0x20, _) => id,
            (0x21, _) => low_id,
            (0x30, 0x04) => 1,
            (0x60, 0x04) => high,
            (0x61, 0x04) => low,
            _ => 0,
        })
    }

    fn config_write(&mut self, register: u8, value: u8) -> Result<(), String> {
        assert!(self.held);
        match register {
            _ if !self.configuring => {}
            0x02 => {
                assert_eq!(self.index, 0x2E, "A second chip was closed.");
                self.configuring = value & 0x02 == 0;
            }
            0x07 => self.device = value,
            _ => panic!("Configuration register {register:02X} was changed."),
        }
        Ok(())
    }

    fn allow_found_ports(&mut self) -> Result<(), String> {
        assert!(self.held && self.configuring);
        (self.allowed, self.device) = (true, 0xFE);
        Ok(())
    }

    fn read(&mut self, port: u16) -> Result<u8, String> {
        assert!(self.held);
        if !self.allowed || !(self.base + 5..=self.base + 6).contains(&port) {
            return Err("The port isn't allowed.".into());
        }
        let banked = self.registers.get(&0x06).copied().unwrap_or_default() & 0x60 != 0 && !matches!(self.address, 0x06 | 0x58);
        Ok(match port - self.base {
            _ if self.gone => 0xFF,
            5 if self.id == 0x8688 => 0,
            5 => self.address,
            _ if banked => 0xEE,
            _ => self.registers.get(&self.address).copied().unwrap_or_default(),
        })
    }

    fn write(&mut self, port: u16, value: u8) -> Result<(), String> {
        assert!(self.held);
        if port == self.index {
            self.keys.push(value);
            let last = if self.index == 0x4E { 0xAA } else { 0x55 };
            if self.keys.ends_with(&[0x87, 0x01, 0x55, last]) {
                (self.configuring, self.entered) = (true, true);
            }
            return Ok(());
        }
        if !self.allowed || !(self.base + 5..=self.base + 6).contains(&port) {
            return Err("The port isn't allowed.".into());
        }
        if self.gone {
            return Ok(());
        }
        if port == self.base + 5 {
            self.address = value;
            return Ok(());
        }
        self.writes.push((self.address, value));
        // The chip takes a duty only in manual mode.
        let automatic = self.mode_of(self.address).is_some_and(|mode| self.registers.get(&mode).copied().unwrap_or_default() & 0x80 != 0);
        if self.stuck != Some(self.address) && !automatic {
            self.registers.insert(self.address, value);
        }
        Ok(())
    }
}

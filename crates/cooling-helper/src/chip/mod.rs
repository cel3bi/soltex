//! Super I/O chips that measure and set the motherboard's fans.

mod ite;
mod nuvoton;

#[cfg(test)]
pub mod fakes;

use serde::{Deserialize, Serialize};

use crate::ports::{Ports, hold};

/// How a header is controlled, as the chip stores it. Kept from before the helper took a header, to put back exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Setting {
    /// The whole mode register.
    pub mode: u8,
    pub duty: u8,
    /// The chip sets the header's speed at all, instead of only turning it on or off.
    pub regulated: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub rpm: i32,
    /// Percent; `None` for a header whose speed the chip can't set.
    pub duty: Option<i32>,
    /// The header runs at a fixed duty, not on the chip's own curve.
    pub manual: bool,
}

/// A super I/O chip. Each call takes the bus for itself and first makes sure the chip still answers.
pub trait Chip: Send {
    fn name(&self) -> &'static str;
    /// The name as header ids spell it.
    fn key(&self) -> &'static str;
    fn read(&mut self) -> Result<Vec<Header>, String>;
    fn setting(&mut self, header: usize) -> Result<Setting, String>;
    fn is_manual(&self, setting: Setting) -> bool;
    /// Holds a header at `duty` percent.
    fn drive(&mut self, header: usize, duty: i32) -> Result<(), String>;
    /// Puts back what `setting` read before the header was driven.
    fn restore(&mut self, header: usize, setting: Setting) -> Result<(), String>;
}

const SILENT: &str = "The fan chip isn't answering.";
const KEPT: &str = "The fan chip kept its own control.";
const NOT_RESTORED: &str = "The fan chip didn't take its own control back.";

/// What looking for one maker's chips came to.
enum Found<T> {
    Chip(T),
    /// One of that maker's, but its fan part is off or answers nowhere sensible.
    Unusable,
    Nothing,
}

/// Looks for a known chip at `ports`.
pub fn detect(mut ports: Box<dyn Ports>) -> Result<Option<Box<dyn Chip>>, String> {
    let mut held = hold(&mut *ports)?;
    match nuvoton::find(&mut *held)? {
        Found::Chip(at) => {
            drop(held);
            return Ok(Some(Box::new(at.with(ports))));
        }
        Found::Unusable => return Ok(None),
        Found::Nothing => {}
    }
    let Found::Chip(at) = ite::find(&mut *held)? else { return Ok(None) };
    drop(held);
    Ok(Some(Box::new(at.with(ports))))
}

fn config_word(ports: &mut dyn Ports, register: u8) -> Result<u16, String> {
    Ok(u16::from_be_bytes([ports.config_read(register)?, ports.config_read(register + 1)?]))
}

/// The address of the selected device, once it reads the same twice and makes sense for a block of eight ports.
fn base_address(ports: &mut dyn Ports) -> Result<Option<u16>, String> {
    let first = config_word(ports, 0x60)?;
    std::thread::sleep(std::time::Duration::from_millis(1));
    let base = first & 0xFFF8;
    Ok((config_word(ports, 0x60)? == first && (0x100..0x1000).contains(&base)).then_some(base))
}

/// Rounded up, so a header never runs below what was asked.
fn to_raw(duty: i32) -> u8 {
    ((duty.clamp(0, 100) * 255 + 99) / 100) as u8
}

fn to_percent(raw: u8) -> i32 {
    (i32::from(raw) * 100 + 127) / 255
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duties_never_lose_a_percent() {
        for duty in 0..=100 {
            assert!(f64::from(to_raw(duty)) / 2.55 >= f64::from(duty), "{duty}%");
            assert_eq!(to_percent(to_raw(duty)), duty);
        }
        assert_eq!((to_raw(25), to_raw(30), to_raw(100), to_raw(-5), to_raw(400)), (64, 77, 255, 0, 255));
    }
}

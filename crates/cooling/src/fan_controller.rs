//! The NZXT RGB & Fan Controller and Smart Device V2: their message format, and the open controller.
//!
//! Written from the published protocol notes and checked against a 1E71:201F controller. Reports are 64 bytes and their
//! first byte is the message type. The controller only takes fixed duties (no stored curves) and keeps the last one while
//! it has power:
//! - `60 02 01 E8 03 01 E8 03`: report every second. `60 03`: look for fans again (resets duties).
//! - `67 02`: speeds. Fan type per channel at byte 16+i (1 DC, 2 PWM), rpm at 24+2i (low byte first), duty at 40+i.
//!   `67 04` carries voltages.
//! - `62 01 mm d0 d1 d2`: set duties; bit i of mm selects channel i. A duty of 0 stops a fan, so every channel is always
//!   sent, inside the limits.

use std::sync::Arc;

use crate::clock::Clock;
use crate::curve::{FAN_MINIMUM, FULL};
use crate::device::{Link, patience};
use crate::hid::{HidBus, HidDeviceInfo};
use crate::overlapped::Event;

pub(crate) const NAME: &str = "NZXT RGB & Fan Controller";
const VENDOR: u16 = 0x1E71;
pub(crate) const CHANNELS: usize = 3;
const PRODUCTS: [u16; 10] = [0x2006, 0x200D, 0x200F, 0x2009, 0x200E, 0x2010, 0x2011, 0x2019, 0x2020, 0x201F];

pub(crate) fn supports(vendor: u16, product: u16) -> bool {
    vendor == VENDOR && PRODUCTS.contains(&product)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FanKind {
    /// Nothing is plugged into the channel.
    #[default]
    None,
    Dc,
    Pwm,
}

/// One speed report, per channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FanControllerStatus {
    pub kinds: [FanKind; CHANNELS],
    pub rpm: [i32; CHANNELS],
    pub duty: [i32; CHANNELS],
}

pub(crate) const REPORT_EVERY_SECOND: [u8; 8] = [0x60, 0x02, 0x01, 0xE8, 0x03, 0x01, 0xE8, 0x03];
pub(crate) const FIND_FANS: [u8; 2] = [0x60, 0x03];

pub(crate) fn parse_status(report: &[u8]) -> Option<FanControllerStatus> {
    if report.len() < 57 || !report.starts_with(&[0x67, 0x02]) {
        return None;
    }
    Some(FanControllerStatus {
        kinds: std::array::from_fn(|i| match report[16 + i] {
            1 => FanKind::Dc,
            2 => FanKind::Pwm,
            _ => FanKind::None,
        }),
        rpm: std::array::from_fn(|i| i32::from(u16::from_le_bytes([report[24 + 2 * i], report[25 + 2 * i]]))),
        duty: std::array::from_fn(|i| i32::from(report[40 + i]).min(FULL)),
    })
}

/// The report that sets every channel. Refuses duties below 25% or above 100%.
pub(crate) fn duties_report(duties: [i32; CHANNELS]) -> Result<[u8; 11], String> {
    if let Some(duty) = duties.iter().find(|duty| !(FAN_MINIMUM..=FULL).contains(duty)) {
        return Err(format!("Duty {duty}% is outside {FAN_MINIMUM}–100%."));
    }
    let mut report = [0; 11];
    report[..3].copy_from_slice(&[0x62, 0x01, (1 << CHANNELS) - 1]);
    for (slot, duty) in report[3..].iter_mut().zip(duties) {
        *slot = duty as u8;
    }
    Ok(report)
}

/// The open controller: three fan channels at fixed duties.
pub(crate) struct FanController {
    pub link: Link<FanControllerStatus>,
}

impl FanController {
    /// Opens the controller and waits for its first speed report. When it reports nothing (it lost power since anything
    /// set it up) and `may_write`, it is asked to report every second; failing that, to look for its fans, which resets
    /// their duties until Soltex sets them.
    pub fn open(bus: &dyn HidBus, info: &HidDeviceInfo, may_write: bool, clock: Arc<dyn Clock>, stop: &Event) -> Result<Self, String> {
        let controller = Self { link: Link::open(bus, info, clock, parse_status)? };
        let link = &controller.link;
        if !link.wait(0, patience(2500), stop) && may_write && !stop.is_set() {
            link.write(&REPORT_EVERY_SECOND)?;
            if !link.wait(0, patience(2500), stop) && !stop.is_set() {
                controller.find_fans(stop)?;
            }
        }
        Ok(controller)
    }

    /// Asks the controller to look for its fans again, so a fan plugged in since it last had power is found. This resets
    /// its duties for a moment; the caller sets them right after.
    pub fn find_fans(&self, stop: &Event) -> Result<(), String> {
        let seen = self.link.count();
        self.link.write(&FIND_FANS)?;
        self.link.write(&REPORT_EVERY_SECOND)?;
        self.link.wait(seen, patience(3000), stop);
        Ok(())
    }

    /// Sets all three channels to one duty.
    pub fn set_duty(&self, duty: i32) -> Result<(), String> {
        self.link.write(&duties_report([duty; CHANNELS])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_captured_status_is_understood() {
        // Captured from a 1E71:201F controller with firmware 1.7.0, without its serial number.
        let mut report = [0; 64];
        report[..2].copy_from_slice(&[0x67, 0x02]);
        report[14..19].copy_from_slice(&[0x03, 0xFF, 0x02, 0x02, 0x00]);
        report[24..28].copy_from_slice(&[0x3E, 0x02, 0x43, 0x02]);
        report[40..43].copy_from_slice(&[25; 3]);
        let status = FanControllerStatus { kinds: [FanKind::Pwm, FanKind::Pwm, FanKind::None], rpm: [574, 579, 0], duty: [25; 3] };
        assert_eq!(parse_status(&report), Some(status));
        assert_eq!(parse_status(&report[..56]), None);
        report[1] = 0x04;
        assert_eq!(parse_status(&report), None, "a voltage report");
    }

    #[test]
    fn duty_reports_set_every_channel_and_refuse_unsafe_duties() {
        assert_eq!(duties_report([30, 40, 100]).unwrap(), [0x62, 0x01, 0x07, 30, 40, 100, 0, 0, 0, 0, 0]);
        for duties in [[0, 40, 40], [24, 40, 40], [40, 101, 40], [40, 40, -1]] {
            assert!(duties_report(duties).is_err(), "{duties:?}");
        }
    }

    #[test]
    fn only_fan_controllers_are_supported() {
        assert!(supports(0x1E71, 0x201F) && supports(0x1E71, 0x2006));
        assert!(!supports(0x1E71, 0x300E) && !supports(0x0000, 0x201F));
    }
}

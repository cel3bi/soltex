//! The NZXT Kraken 2023 (USB 1E71:300E): its message format, and the open cooler.
//!
//! Written from the published protocol notes and checked against the device. Reports are 64 bytes and their first byte is
//! the message type:
//! - `70 02 01 B8 01`, `70 01`: start reporting status every half second.
//! - `74 01` asks for status; status arrives as `75 01` (asked) or `75 02` (reported): coolant °C at byte 15 with tenths
//!   at 16, pump rpm at 17–18 and duty at 19, fan rpm at 23–24 and duty at 25 (rpm low byte first).
//! - `72 cc 01 ff` + 40 duties stores a curve for 20–59 °C, one percent value per degree (cc 01 pump, 02 fans; ff 01 for
//!   the fans). The cooler itself follows it, with or without software running, until it loses power.

use std::sync::Arc;
use std::time::Duration;

use crate::clock::Clock;
use crate::curve::{CurveRange, FAN_MINIMUM, FULL, FanCurve, PUMP_MINIMUM, whole_percent};
use crate::device::{Link, patience};
use crate::hid::{HidBus, HidDeviceInfo};
use crate::overlapped::Event;

pub(crate) const NAME: &str = "NZXT Kraken 2023";
pub(crate) const VENDOR: u16 = 0x1E71;
const KRAKEN_2023: u16 = 0x300E;
/// A stored curve has one duty per degree from 20 to 59 °C.
const LOWEST: i32 = 20;
pub(crate) const POINTS: usize = 40;

pub(crate) type StoredCurve = [u8; POINTS];

pub(crate) fn supports(vendor: u16, product: u16) -> bool {
    vendor == VENDOR && product == KRAKEN_2023
}

/// One status report. `coolant` is `None` when the cooler's sensor reads nonsense.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct KrakenStatus {
    pub coolant: Option<f64>,
    pub pump_rpm: i32,
    pub pump_duty: i32,
    pub fan_rpm: i32,
    pub fan_duty: i32,
}

pub(crate) const START_REPORTING: [u8; 5] = [0x70, 0x02, 0x01, 0xB8, 0x01];
pub(crate) const FINISH_START: [u8; 2] = [0x70, 0x01];
pub(crate) const STATUS_REQUEST: [u8; 2] = [0x74, 0x01];

pub(crate) fn parse_status(report: &[u8]) -> Option<KrakenStatus> {
    if report.len() < 26 || report[0] != 0x75 || !matches!(report[1], 0x01 | 0x02) {
        return None;
    }
    let (whole, tenths) = (report[15], report[16]);
    let coolant = Some(f64::from(whole) + f64::from(tenths) / 10.0).filter(|c| tenths <= 9 && CurveRange::COOLANT.is_sane(*c));
    let rpm = |at: usize| i32::from(u16::from_le_bytes([report[at], report[at + 1]]));
    let duty = |at: usize| i32::from(report[at]).min(FULL);
    Some(KrakenStatus { coolant, pump_rpm: rpm(17), pump_duty: duty(19), fan_rpm: rpm(23), fan_duty: duty(25) })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Pump,
    Fans,
}

impl Channel {
    const fn minimum(self) -> i32 {
        if matches!(self, Self::Pump) { PUMP_MINIMUM } else { FAN_MINIMUM }
    }

    /// The 40 duties to store for a curve: rounded up, never below the channel's minimum, 100% from the full-speed point
    /// and at the last point.
    pub fn stored(self, curve: &FanCurve) -> StoredCurve {
        let safe = curve.sanitize(self.minimum(), CurveRange::COOLANT);
        std::array::from_fn(|index| {
            let temperature = LOWEST + index as i32;
            let full = temperature >= CurveRange::COOLANT.full_speed || index == POINTS - 1;
            let duty = if full { FULL } else { whole_percent(safe.duty_at(f64::from(temperature))) };
            duty.clamp(self.minimum(), FULL) as u8
        })
    }
}

pub(crate) const FULL_SPEED: StoredCurve = [FULL as u8; POINTS];

/// The report that stores a curve. Refuses duties outside the safety limits, so no caller can send the pump below 30% or
/// the fans below 25%.
pub(crate) fn curve_report(channel: Channel, duties: &StoredCurve) -> Result<Vec<u8>, String> {
    let minimum = channel.minimum();
    if let Some(duty) = duties.iter().find(|duty| !(minimum..=FULL).contains(&i32::from(**duty))) {
        return Err(format!("Duty {duty}% is outside {minimum}–100%."));
    }
    let mut report = match channel {
        Channel::Pump => vec![0x72, 0x01, 0x01, 0x00],
        Channel::Fans => vec![0x72, 0x02, 0x01, 0x01],
    };
    report.extend_from_slice(duties);
    Ok(report)
}

/// The duty the cooler runs at for a coolant temperature, given the duties it stores (it uses the whole degree).
pub(crate) fn stored_duty_at(duties: &StoredCurve, coolant: f64) -> i32 {
    let index = (coolant.floor() as i32 - LOWEST).clamp(0, POINTS as i32 - 1);
    i32::from(duties[index as usize])
}

/// The open cooler. It stores curves rather than following the temperature from here, so the cooler keeps them when
/// Soltex is closed or stops.
pub(crate) struct Kraken {
    pub link: Link<KrakenStatus>,
}

impl Kraken {
    /// Opens the cooler and waits for its first status. It asks for status when none is reported; asking changes nothing
    /// on the cooler, so it is allowed while another program controls it.
    pub fn open(bus: &dyn HidBus, info: &HidDeviceInfo, clock: Arc<dyn Clock>, stop: &Event) -> Result<Self, String> {
        let cooler = Self { link: Link::open(bus, info, clock, parse_status)? };
        if !cooler.link.wait(0, patience(1200), stop) {
            cooler.ask(stop)?;
        }
        Ok(cooler)
    }

    /// Asks for a status when the last one is more than a second and a half old.
    pub fn refresh(&self, stop: &Event) -> Result<(), String> {
        if self.link.age().is_some_and(|age| age < Duration::from_millis(1500)) { Ok(()) } else { self.ask(stop) }
    }

    fn ask(&self, stop: &Event) -> Result<(), String> {
        let seen = self.link.count();
        self.link.write(&STATUS_REQUEST)?;
        self.link.wait(seen, patience(2000), stop);
        Ok(())
    }

    /// Makes the cooler report its status every half second (needed after it lost power).
    pub fn start_reporting(&self) -> Result<(), String> {
        self.link.write(&START_REPORTING)?;
        self.link.write(&FINISH_START)
    }

    /// Stores both curves, with a pause between them: the cooler can drop changes that arrive together.
    pub fn store(&self, pump: &StoredCurve, fans: &StoredCurve) -> Result<(), String> {
        let (pump, fans) = (curve_report(Channel::Pump, pump)?, curve_report(Channel::Fans, fans)?);
        self.link.write(&pump)?;
        std::thread::sleep(patience(200));
        self.link.write(&fans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from a cooler with firmware 2.0.0, without its serial number.
    fn captured() -> [u8; 64] {
        let mut report = [0; 64];
        report[..2].copy_from_slice(&[0x75, 0x02]);
        report[14..28].copy_from_slice(&[0x01, 0x1E, 0x08, 0x67, 0x08, 0x37, 0x37, 0x01, 0xFF, 0xEC, 0x02, 0x1E, 0x1E, 0x00]);
        report
    }

    #[test]
    fn a_captured_status_is_understood() {
        let mut report = captured();
        let status = KrakenStatus { coolant: Some(30.8), pump_rpm: 2151, pump_duty: 55, fan_rpm: 748, fan_duty: 30 };
        assert_eq!(parse_status(&report), Some(status));
        report[1] = 0x01;
        assert_eq!(parse_status(&report), Some(status), "one that was asked for");
        report[0] = 0x11;
        assert_eq!(parse_status(&report), None, "a firmware reply");
        assert_eq!(parse_status(&captured()[..20]), None);
    }

    #[test]
    fn a_nonsense_coolant_reading_counts_as_none() {
        for (whole, tenths) in [(0xFF, 0xFF), (90, 0), (2, 0), (30, 12)] {
            let mut report = captured();
            (report[15], report[16]) = (whole, tenths);
            let status = parse_status(&report).unwrap();
            assert_eq!((status.coolant, status.pump_rpm), (None, 2151), "{whole}.{tenths}");
        }
    }

    #[test]
    fn stored_duties_round_up_and_are_never_unsafe() {
        let pump = Channel::Pump.stored(&FanCurve::new(&[(20, 10), (40, 70)]));
        assert!(pump.iter().all(|d| (30..=100).contains(d)));
        assert_eq!((pump[0], pump[40 - 20], pump[39]), (30, 70, 100));
        assert!(pump[30..].iter().all(|d| *d == 100), "not full speed from 50 °C");
        let fans = Channel::Fans.stored(&FanCurve::new(&[(30, 30), (35, 45)]));
        assert_eq!(fans[31 - 20], 33);
        assert_eq!(Channel::Fans.stored(&FanCurve::new(&[(30, 30), (37, 52)]))[31 - 20], 34); // 33.14
        assert_eq!([31.9, 30.8, 75.0, -4.0].map(|coolant| stored_duty_at(&fans, coolant)), [33, 30, 100, 30]);
    }

    #[test]
    fn curve_reports_have_the_documented_form_and_refuse_unsafe_duties() {
        let pump = curve_report(Channel::Pump, &[50; POINTS]).unwrap();
        assert_eq!((&pump[..4], pump.len()), (&[0x72, 0x01, 0x01, 0x00][..], 44));
        assert_eq!(curve_report(Channel::Fans, &[25; POINTS]).unwrap()[..4], [0x72, 0x02, 0x01, 0x01]);
        for (channel, duty) in [(Channel::Pump, 29), (Channel::Fans, 24), (Channel::Fans, 101), (Channel::Pump, 0)] {
            let mut duties = [60; POINTS];
            duties[17] = duty;
            assert!(curve_report(channel, &duties).is_err(), "{channel:?} at {duty}%");
        }
        assert_eq!(curve_report(Channel::Pump, &[29; POINTS]).unwrap_err(), "Duty 29% is outside 30–100%.");
    }

    #[test]
    fn only_the_tested_model_is_driven() {
        assert!(supports(0x1E71, 0x300E));
        assert!(!supports(0x1E71, 0x3008) && !supports(0x1E71, 0x201F) && !supports(0x1234, 0x300E));
    }
}

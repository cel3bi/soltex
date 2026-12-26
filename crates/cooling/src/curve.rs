//! Temperature-to-duty curves and the limits every duty respects.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The pump never runs slower than this (percent). The Kraken itself accepts 20%; 30% keeps it quiet at light load, and
/// every curve brings it back up as the coolant warms.
pub const PUMP_MINIMUM: i32 = 30;
/// Fans never run slower than this (percent); below it some fans stall.
pub const FAN_MINIMUM: i32 = 25;
pub const FULL: i32 = 100;
/// The duty case fans get when Soltex stops driving them (it quits or the switch is turned off).
pub const CASE_FANS_WHEN_CLOSED: i32 = 40;
/// A reading older than this counts as a failed sensor.
pub const STALE_AFTER: Duration = Duration::from_secs(10);

/// What a curve's temperature axis measures, with the range and safety points that go with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CurveSource {
    #[default]
    Coolant,
    GraphicsCard,
    Processor,
}

/// The temperature range a curve can use, where everything runs at 100%, and how far it must cool before slowing down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveRange {
    pub lowest: i32,
    pub highest: i32,
    pub full_speed: i32,
    pub hysteresis: f64,
    sane_lowest: f64,
    sane_highest: f64,
}

impl CurveRange {
    /// The Kraken stores 20–59 °C and forces its pump to 100% at 60 °C; Soltex runs everything at 100% from 50 °C.
    /// Readings below 5 or above 70 °C are nonsense for a liquid loop.
    pub const COOLANT: Self = Self::new(20, 60, 50, 2.0, 5.0, 70.0);
    /// 100% for the case fans from 85 °C.
    pub const GRAPHICS_CARD: Self = Self::new(20, 100, 85, 4.0, 5.0, 120.0);
    /// Package temperature, read by the cooling helper: 100% for the motherboard fans from 90 °C.
    pub const PROCESSOR: Self = Self::new(20, 100, 90, 5.0, 5.0, 115.0);

    const fn new(lowest: i32, highest: i32, full_speed: i32, hysteresis: f64, sane_lowest: f64, sane_highest: f64) -> Self {
        Self { lowest, highest, full_speed, hysteresis, sane_lowest, sane_highest }
    }

    pub const fn of(source: CurveSource) -> Self {
        match source {
            CurveSource::Coolant => Self::COOLANT,
            CurveSource::GraphicsCard => Self::GRAPHICS_CARD,
            CurveSource::Processor => Self::PROCESSOR,
        }
    }

    /// True when a reading can be trusted.
    pub fn is_sane(&self, value: f64) -> bool {
        value >= self.sane_lowest && value <= self.sane_highest
    }
}

/// At `temperature` °C, run at `duty` percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CurvePoint {
    #[serde(default)]
    pub temperature: i32,
    #[serde(default)]
    pub duty: i32,
}

/// Temperature to duty: straight lines between points, flat beyond the ends.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FanCurve {
    #[serde(default, deserialize_with = "crate::json::points")]
    pub points: Vec<CurvePoint>,
}

impl FanCurve {
    pub const MINIMUM_POINTS: usize = 2;
    pub const MAXIMUM_POINTS: usize = 8;

    pub fn new(points: &[(i32, i32)]) -> Self {
        Self { points: points.iter().map(|&(temperature, duty)| CurvePoint { temperature, duty }).collect() }
    }

    /// The duty at `temperature`; the last point's duty above the curve, the first's below it. Without points, or
    /// without a real temperature, 100%.
    pub fn duty_at(&self, temperature: f64) -> f64 {
        let (Some(first), Some(last)) = (self.points.first(), self.points.last()) else { return f64::from(FULL) };
        if temperature.is_nan() {
            return f64::from(FULL);
        }
        if temperature <= f64::from(first.temperature) {
            return f64::from(first.duty);
        }
        for pair in self.points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if temperature > f64::from(b.temperature) {
                continue;
            }
            if a.temperature == b.temperature {
                return f64::from(b.duty);
            }
            let along = (temperature - f64::from(a.temperature)) / f64::from(b.temperature - a.temperature);
            return f64::from(a.duty) + f64::from(b.duty - a.duty) * along;
        }
        f64::from(last.duty)
    }

    /// A curve that is safe to send: points inside the range, duties between `minimum` and 100, sorted, never lower at a
    /// higher temperature, and 100% from the range's full-speed point. A curve without usable points becomes flat 100%.
    pub fn sanitize(&self, minimum: i32, range: CurveRange) -> Self {
        let floor = minimum.clamp(0, FULL);
        let mut by_temperature = std::collections::BTreeMap::new();
        for point in &self.points {
            by_temperature.insert(point.temperature.clamp(range.lowest, range.highest), point.duty.clamp(floor, FULL));
        }
        let mut points = Vec::new();
        let mut highest = floor;
        for (temperature, duty) in by_temperature {
            if temperature > range.full_speed {
                break;
            }
            highest = highest.max(if temperature == range.full_speed { FULL } else { duty });
            points.push(CurvePoint { temperature, duty: highest });
        }
        points.truncate(Self::MAXIMUM_POINTS - 1);
        let end = CurvePoint { temperature: range.full_speed, duty: FULL };
        match points.last_mut() {
            None => return Self::flat(FULL, range),
            Some(last) if last.temperature == range.full_speed => *last = end,
            Some(_) => points.push(end),
        }
        Self { points }
    }

    /// The same duty everywhere below the full-speed point, then 100%.
    pub fn flat(duty: i32, range: CurveRange) -> Self {
        if duty >= FULL {
            return Self::new(&[(range.lowest, FULL), (range.full_speed, FULL)]);
        }
        Self::new(&[(range.lowest, duty), (range.full_speed - 1, duty), (range.full_speed, FULL)])
    }
}

/// "20 °C 25%, 35 °C 45%", for screen readers and the page.
impl fmt::Display for FanCurve {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, point) in self.points.iter().enumerate() {
            let separator = if index == 0 { "" } else { ", " };
            write!(f, "{separator}{} °C {}%", point.temperature, point.duty)?;
        }
        Ok(())
    }
}

/// Rounds a duty up to a whole percent, forgiving what floating point adds to a whole one.
pub(crate) fn whole_percent(duty: f64) -> i32 {
    (duty - 1e-9).ceil() as i32
}

/// Turns a temperature into a duty for fans that are driven live, with hysteresis: the duty rises as soon as the curve
/// asks for more, but falls only once the temperature is [`CurveRange::hysteresis`] degrees below where the curve would
/// ask for the current duty, and then a little at a time, so the fans don't hunt up and down around one temperature. A
/// missing or nonsense temperature gives 100%.
#[derive(Debug, Default)]
pub struct DutyFollower {
    duty: Option<f64>,
}

impl DutyFollower {
    /// The most the duty drops in one step (percent).
    pub const MAXIMUM_DROP: f64 = 2.0;

    pub fn next(&mut self, temperature: Option<f64>, curve: &FanCurve, range: CurveRange, minimum: i32) -> i32 {
        let Some(now) = temperature.filter(|t| range.is_sane(*t)) else {
            self.duty = Some(f64::from(FULL));
            return FULL;
        };
        let safe = curve.sanitize(minimum, range);
        let (up, down) = (safe.duty_at(now), safe.duty_at(now + range.hysteresis));
        let next = match self.duty {
            Some(current) if up <= current => {
                if down < current {
                    down.max(current - Self::MAXIMUM_DROP)
                } else {
                    current
                }
            }
            _ => up,
        };
        let next = next.clamp(f64::from(minimum), f64::from(FULL));
        self.duty = Some(next);
        whole_percent(next)
    }

    /// Forgets the last duty (after the fans were set some other way).
    pub fn reset(&mut self) {
        self.duty = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(points: &[(i32, i32)]) -> FanCurve {
        FanCurve::new(points)
    }

    #[track_caller]
    fn near(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 0.001, "{actual} instead of {expected}");
    }

    #[test]
    fn a_curve_interpolates_between_points_and_is_flat_beyond_its_ends() {
        let two = curve(&[(30, 30), (40, 50)]);
        for (temperature, duty) in [(10.0, 30.0), (35.0, 40.0), (70.0, 50.0), (f64::NAN, 100.0)] {
            near(two.duty_at(temperature), duty);
        }
        near(FanCurve::default().duty_at(30.0), 100.0);
        let flat = FanCurve::flat(35, CurveRange::COOLANT);
        for (temperature, duty) in [(33.0, 35.0), (49.0, 35.0), (50.0, 100.0)] {
            near(flat.duty_at(temperature), duty);
        }
        assert_eq!(flat.sanitize(25, CurveRange::COOLANT), flat);
    }

    #[test]
    fn a_safe_curve_keeps_minimums_order_rising_duties_and_full_speed() {
        // 25 -> 50 (minimum), 35 -> 60 (the last one wins), 45 -> 60 (never lower), 50 -> 100 (full speed), 55 dropped.
        let safe = curve(&[(45, 30), (25, 10), (35, 20), (55, 40), (35, 60)]).sanitize(50, CurveRange::COOLANT);
        assert_eq!(safe.to_string(), "25 °C 50%, 35 °C 60%, 45 °C 60%, 50 °C 100%");
        assert_eq!(FanCurve::default().sanitize(25, CurveRange::COOLANT).to_string(), "20 °C 100%, 50 °C 100%");
        let many: Vec<_> = (0..20).map(|i| (20 + i, 30 + i)).collect();
        let trimmed = curve(&many).sanitize(25, CurveRange::COOLANT);
        assert_eq!(trimmed.points.len(), FanCurve::MAXIMUM_POINTS);
        assert_eq!(trimmed.points.last(), Some(&CurvePoint { temperature: 50, duty: 100 }));
        assert_eq!(curve(&[(20, 25), (90, 40)]).sanitize(25, CurveRange::GRAPHICS_CARD).to_string(), "20 °C 25%, 85 °C 100%");
        let extreme = curve(&[(i32::MIN, i32::MIN), (i32::MAX, i32::MAX)]).sanitize(25, CurveRange::PROCESSOR);
        assert_eq!(extreme.to_string(), "20 °C 25%, 90 °C 100%");
    }

    #[test]
    fn a_duty_rises_at_once_and_falls_only_past_the_hysteresis() {
        let two = curve(&[(30, 30), (40, 50)]);
        let mut follower = DutyFollower::default();
        // 37 + 2 asks 48 and 36 + 2 asks 46, so 46 stays; 34 + 2 asks 42, reached 2 at a time.
        for (temperature, duty) in [(35, 40), (38, 46), (37, 46), (36, 46), (34, 44), (34, 42), (34, 42)] {
            assert_eq!(follower.next(Some(f64::from(temperature)), &two, CurveRange::COOLANT, 25), duty, "at {temperature} °C");
        }
        follower.reset();
        assert_eq!(follower.next(Some(30.0), &two, CurveRange::COOLANT, 25), 30);
        let low = curve(&[(30, 10), (40, 50)]);
        assert_eq!(DutyFollower::default().next(Some(10.0), &low, CurveRange::COOLANT, 25), 25);
    }

    #[test]
    fn without_a_sane_temperature_everything_runs_at_full_speed() {
        let two = curve(&[(30, 30), (40, 50)]);
        for (temperature, range) in [
            (None, CurveRange::COOLANT),
            (Some(95.0), CurveRange::COOLANT),
            (Some(f64::NAN), CurveRange::COOLANT),
            (Some(0.5), CurveRange::GRAPHICS_CARD),
            (Some(250.0), CurveRange::PROCESSOR),
        ] {
            assert_eq!(DutyFollower::default().next(temperature, &two, range, 25), 100, "at {temperature:?}");
        }
    }
}

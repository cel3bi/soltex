//! What the user chose on the Cooling page, and the presets.

use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::board::BoardConfig;
use crate::curve::{CASE_FANS_WHEN_CLOSED, CurveRange, CurveSource, FAN_MINIMUM, FULL, FanCurve, PUMP_MINIMUM};
use crate::json;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CoolingPreset {
    #[default]
    Quiet,
    Balanced,
    Performance,
    Custom,
}

impl CoolingPreset {
    pub const ALL: [Self; 4] = [Self::Quiet, Self::Balanced, Self::Performance, Self::Custom];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Quiet => "Quiet",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
            Self::Custom => "Custom",
        }
    }
}

/// The things a curve can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoolingTarget {
    Pump,
    RadiatorFans,
    CaseFans,
    BoardFans,
}

impl CoolingTarget {
    pub const ALL: [Self; 4] = [Self::Pump, Self::RadiatorFans, Self::CaseFans, Self::BoardFans];

    pub const fn minimum(self) -> i32 {
        if matches!(self, Self::Pump) { PUMP_MINIMUM } else { FAN_MINIMUM }
    }
}

/// Control is off until the user turns it on; with it off Soltex only reads the devices, and only while the page is open.
///
/// Saved as the `Cooling` part of Soltex's settings file. Loading never fails: a field that can't be read keeps its
/// default and the rest is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct CoolingSettings {
    /// Soltex stores the pump and radiator fan curves in the Kraken.
    pub control_kraken: bool,
    /// Soltex drives the case fans on the fan controller.
    pub control_case_fans: bool,
    pub preset: CoolingPreset,
    pub pump_curve: FanCurve,
    pub radiator_curve: FanCurve,
    pub case_curve: FanCurve,
    /// The cooling helper drives the motherboard's fan headers from the processor temperature.
    pub control_board_fans: bool,
    pub board_curve: FanCurve,
    /// The helper also drives headers that report no speed (fans on a hub that doesn't report theirs).
    pub board_include_silent: bool,
    /// The temperature the case fans follow: the coolant or the graphics card.
    pub case_source: CurveSource,
    /// The case fans' duty when Soltex stops driving them.
    pub case_fans_when_closed: i32,
}

impl Default for CoolingSettings {
    fn default() -> Self {
        let quiet = |target, source| preset_curve(CoolingPreset::Quiet, target, source);
        Self {
            control_kraken: false,
            control_case_fans: false,
            preset: CoolingPreset::Quiet,
            pump_curve: quiet(CoolingTarget::Pump, CurveSource::Coolant),
            radiator_curve: quiet(CoolingTarget::RadiatorFans, CurveSource::Coolant),
            case_curve: quiet(CoolingTarget::CaseFans, CurveSource::Coolant),
            control_board_fans: false,
            board_curve: quiet(CoolingTarget::BoardFans, CurveSource::Processor),
            board_include_silent: false,
            case_source: CurveSource::Coolant,
            case_fans_when_closed: CASE_FANS_WHEN_CLOSED,
        }
    }
}

impl CoolingSettings {
    /// The same curves, driving nothing.
    pub fn only_read(self) -> Self {
        Self { control_kraken: false, control_case_fans: false, control_board_fans: false, ..self }
    }

    /// What the cooling helper is asked to do.
    pub fn board_config(&self) -> BoardConfig {
        BoardConfig {
            enabled: self.control_board_fans,
            curve: self.safe_curve(CoolingTarget::BoardFans),
            headers: Vec::new(),
            include_silent: self.board_include_silent,
        }
    }

    /// The curve that drives `target`, before safety limits.
    pub fn curve_for(&self, target: CoolingTarget) -> &FanCurve {
        match target {
            CoolingTarget::Pump => &self.pump_curve,
            CoolingTarget::RadiatorFans => &self.radiator_curve,
            CoolingTarget::CaseFans => &self.case_curve,
            CoolingTarget::BoardFans => &self.board_curve,
        }
    }

    pub fn source_for(&self, target: CoolingTarget) -> CurveSource {
        match target {
            CoolingTarget::CaseFans => self.case_source,
            CoolingTarget::BoardFans => CurveSource::Processor,
            CoolingTarget::Pump | CoolingTarget::RadiatorFans => CurveSource::Coolant,
        }
    }

    pub fn range_for(&self, target: CoolingTarget) -> CurveRange {
        CurveRange::of(self.source_for(target))
    }

    /// The curve for `target` with every safety limit applied: what Soltex actually sends.
    pub fn safe_curve(&self, target: CoolingTarget) -> FanCurve {
        self.curve_for(target).sanitize(target.minimum(), self.range_for(target))
    }

    /// Every curve from a preset (the case fan curve for the current source). Custom only changes the name.
    #[must_use]
    pub fn with_preset(mut self, preset: CoolingPreset) -> Self {
        self.preset = preset;
        if preset != CoolingPreset::Custom {
            for target in CoolingTarget::ALL {
                let source = self.source_for(target);
                *self.curve_mut(target) = preset_curve(preset, target, source);
            }
        }
        self
    }

    /// A new source for the case fans; their curve becomes the preset's curve for it (or Quiet's, when custom).
    #[must_use]
    pub fn with_case_source(mut self, source: CurveSource) -> Self {
        let preset = if self.preset == CoolingPreset::Custom { CoolingPreset::Quiet } else { self.preset };
        self.case_source = source;
        self.case_curve = preset_curve(preset, CoolingTarget::CaseFans, source);
        self
    }

    /// One curve edited by hand; the preset becomes Custom.
    #[must_use]
    pub fn with_curve(mut self, target: CoolingTarget, curve: &FanCurve) -> Self {
        *self.curve_mut(target) = curve.sanitize(target.minimum(), self.range_for(target));
        self.preset = CoolingPreset::Custom;
        self
    }

    /// Made valid: safe curves, a closed duty inside the limits, and Quiet's 1.4.0 curves moved to today's.
    #[must_use]
    pub fn normalize(mut self) -> Self {
        // The case fans follow the coolant or the graphics card; the processor drives only the motherboard headers.
        if self.case_source == CurveSource::Processor {
            self.case_source = CurveSource::Coolant;
        }
        for target in CoolingTarget::ALL {
            let source = self.source_for(target);
            if is_quiet_from_140(self.curve_for(target), target, source) {
                *self.curve_mut(target) = preset_curve(CoolingPreset::Quiet, target, source);
            }
            *self.curve_mut(target) = self.safe_curve(target);
        }
        self.case_fans_when_closed = self.case_fans_when_closed.clamp(FAN_MINIMUM, FULL);
        self
    }

    fn curve_mut(&mut self, target: CoolingTarget) -> &mut FanCurve {
        match target {
            CoolingTarget::Pump => &mut self.pump_curve,
            CoolingTarget::RadiatorFans => &mut self.radiator_curve,
            CoolingTarget::CaseFans => &mut self.case_curve,
            CoolingTarget::BoardFans => &mut self.board_curve,
        }
    }
}

/// Quiet's curves in 1.4.0. A curve still exactly like one of them was never edited, so it moves to today's Quiet curve
/// (quieter at light load) instead of keeping the old one.
fn is_quiet_from_140(curve: &FanCurve, target: CoolingTarget, source: CurveSource) -> bool {
    let old: &[(i32, i32)] = match (target, source) {
        (CoolingTarget::Pump, _) => &[(20, 50), (33, 50), (37, 60), (41, 75), (45, 90), (50, 100)],
        (CoolingTarget::RadiatorFans, _) => &[(20, 25), (31, 25), (35, 35), (39, 55), (43, 75), (47, 90), (50, 100)],
        (CoolingTarget::CaseFans, CurveSource::Coolant) => &[(20, 25), (32, 25), (36, 35), (40, 55), (45, 80), (50, 100)],
        _ => return false,
    };
    *curve == FanCurve::new(old)
}

/// The presets, in °C to percent. Quiet holds the minimum duties (pump 30%, fans 25%) up to 36 °C coolant, which light
/// use stays under, then rises quickly, so a game brings the pump to 50% by 39 °C. Performance starts higher. Every
/// preset reaches 100% at the source's full-speed point.
pub fn preset_curve(preset: CoolingPreset, target: CoolingTarget, source: CurveSource) -> FanCurve {
    use CoolingPreset::{Balanced, Performance};
    use CoolingTarget::{BoardFans, CaseFans, Pump, RadiatorFans};
    FanCurve::new(match (preset, target, source) {
        (Balanced, Pump, _) => &[(20, 50), (25, 50), (35, 60), (40, 75), (45, 90), (50, 100)],
        (Performance, Pump, _) => &[(20, 70), (30, 75), (35, 85), (40, 100), (50, 100)],
        (_, Pump, _) => &[(20, 30), (36, 30), (39, 50), (43, 70), (47, 90), (50, 100)],

        (Balanced, RadiatorFans, _) => &[(20, 25), (25, 25), (30, 30), (35, 45), (40, 65), (45, 85), (50, 100)],
        (Performance, RadiatorFans, _) => &[(20, 40), (30, 50), (35, 70), (40, 90), (45, 100), (50, 100)],
        (_, RadiatorFans, _) => &[(20, 25), (36, 25), (39, 40), (43, 60), (47, 85), (50, 100)],

        (Balanced, CaseFans, CurveSource::GraphicsCard) => &[(20, 25), (50, 25), (60, 40), (68, 60), (76, 85), (85, 100)],
        (Performance, CaseFans, CurveSource::GraphicsCard) => &[(20, 40), (45, 45), (55, 60), (65, 80), (75, 100), (85, 100)],
        (_, CaseFans, CurveSource::GraphicsCard) => &[(20, 25), (55, 25), (65, 35), (72, 55), (78, 75), (85, 100)],

        (Balanced, BoardFans, _) => &[(20, 25), (45, 25), (60, 40), (70, 60), (80, 85), (90, 100)],
        (Performance, BoardFans, _) => &[(20, 40), (40, 45), (55, 60), (65, 80), (75, 100), (90, 100)],
        (_, BoardFans, _) => &[(20, 25), (50, 25), (65, 35), (75, 55), (82, 75), (90, 100)],

        (Balanced, CaseFans, _) => &[(20, 25), (28, 25), (33, 40), (38, 60), (43, 85), (50, 100)],
        (Performance, CaseFans, _) => &[(20, 40), (30, 55), (35, 75), (40, 95), (45, 100), (50, 100)],
        (_, CaseFans, _) => &[(20, 25), (36, 25), (40, 40), (44, 65), (48, 90), (50, 100)],
    })
}

const SOURCES: [(&str, CurveSource); 3] =
    [("Coolant", CurveSource::Coolant), ("GraphicsCard", CurveSource::GraphicsCard), ("Processor", CurveSource::Processor)];

/// An enum as Soltex saves it: its name in any case, or its number.
fn named<T: Copy>(value: &Value, names: impl IntoIterator<Item = (&'static str, T)>) -> Option<T> {
    let mut names = names.into_iter();
    match value {
        Value::String(text) => names.find(|(name, _)| name.eq_ignore_ascii_case(text.trim())).map(|(_, value)| value),
        Value::Number(number) => names.nth(usize::try_from(number.as_u64()?).ok()?).map(|(_, value)| value),
        _ => None,
    }
}

impl Serialize for CoolingSettings {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let source = SOURCES.iter().find(|(_, source)| *source == self.case_source).map_or("Coolant", |(name, _)| name);
        let mut out = to.serialize_struct("CoolingSettings", 11)?;
        out.serialize_field("ControlKraken", &self.control_kraken)?;
        out.serialize_field("ControlCaseFans", &self.control_case_fans)?;
        out.serialize_field("Preset", self.preset.name())?;
        out.serialize_field("PumpCurve", &self.pump_curve)?;
        out.serialize_field("RadiatorCurve", &self.radiator_curve)?;
        out.serialize_field("CaseCurve", &self.case_curve)?;
        out.serialize_field("ControlBoardFans", &self.control_board_fans)?;
        out.serialize_field("BoardCurve", &self.board_curve)?;
        out.serialize_field("BoardIncludeSilent", &self.board_include_silent)?;
        out.serialize_field("CaseSource", source)?;
        out.serialize_field("CaseFansWhenClosed", &self.case_fans_when_closed)?;
        out.end()
    }
}

impl<'de> Deserialize<'de> for CoolingSettings {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let Value::Object(fields) = Value::deserialize(from)? else { return Ok(Self::default()) };
        Ok(read(&fields).normalize())
    }
}

fn read(fields: &Map<String, Value>) -> CoolingSettings {
    let start = CoolingSettings::default();
    let flag = |name: &str| fields.get(name).and_then(Value::as_bool).unwrap_or_default();
    let case_source = fields.get("CaseSource").and_then(|v| named(v, SOURCES)).unwrap_or_default();
    // A curve that isn't there starts as Quiet's; one that is there but has no usable points is left to `normalize`,
    // which runs everything at 100%.
    let curve = |name: &str, target, source| match fields.get(name) {
        Some(value @ Value::Object(_)) if value.get("Points").is_some_and(Value::is_array) => {
            serde_json::from_value(value.clone()).unwrap_or_default()
        }
        _ => preset_curve(CoolingPreset::Quiet, target, source),
    };
    CoolingSettings {
        control_kraken: flag("ControlKraken"),
        control_case_fans: flag("ControlCaseFans"),
        preset: fields.get("Preset").and_then(|v| named(v, CoolingPreset::ALL.map(|p| (p.name(), p)))).unwrap_or_default(),
        pump_curve: curve("PumpCurve", CoolingTarget::Pump, CurveSource::Coolant),
        radiator_curve: curve("RadiatorCurve", CoolingTarget::RadiatorFans, CurveSource::Coolant),
        case_curve: curve("CaseCurve", CoolingTarget::CaseFans, case_source),
        control_board_fans: flag("ControlBoardFans"),
        board_curve: curve("BoardCurve", CoolingTarget::BoardFans, CurveSource::Processor),
        board_include_silent: flag("BoardIncludeSilent"),
        case_source,
        case_fans_when_closed: fields.get("CaseFansWhenClosed").and_then(json::whole).unwrap_or(start.case_fans_when_closed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::CurvePoint;

    const REAL: [CoolingPreset; 3] = [CoolingPreset::Quiet, CoolingPreset::Balanced, CoolingPreset::Performance];

    fn sources(target: CoolingTarget) -> &'static [CurveSource] {
        match target {
            CoolingTarget::CaseFans => &[CurveSource::Coolant, CurveSource::GraphicsCard],
            CoolingTarget::BoardFans => &[CurveSource::Processor],
            _ => &[CurveSource::Coolant],
        }
    }

    #[test]
    fn every_preset_is_already_safe_and_in_order() {
        for target in CoolingTarget::ALL {
            for source in sources(target) {
                let range = CurveRange::of(*source);
                let curves = REAL.map(|preset| preset_curve(preset, target, *source));
                for curve in &curves {
                    assert_eq!(*curve, curve.sanitize(target.minimum(), range), "{target:?} on {source:?}");
                    assert_eq!(curve.duty_at(f64::from(range.full_speed)), 100.0);
                }
                for temperature in 20..=100 {
                    let duties = curves.each_ref().map(|curve| curve.duty_at(f64::from(temperature)));
                    assert!(duties.is_sorted(), "{target:?} on {source:?} at {temperature} °C: {duties:?}");
                }
            }
        }
    }

    #[test]
    fn quiet_holds_the_minimums_through_light_use() {
        let quiet = |target| preset_curve(CoolingPreset::Quiet, target, CurveSource::Coolant);
        for tenths in (280..=360).step_by(5) {
            let coolant = f64::from(tenths) / 10.0;
            assert_eq!(quiet(CoolingTarget::Pump).duty_at(coolant), 30.0);
            assert_eq!(quiet(CoolingTarget::RadiatorFans).duty_at(coolant), 25.0);
            assert_eq!(quiet(CoolingTarget::CaseFans).duty_at(coolant), 25.0);
        }
        assert_eq!(quiet(CoolingTarget::Pump).duty_at(39.0), 50.0);
    }

    #[test]
    fn unsafe_values_are_made_safe() {
        let odd = r#"{"Preset":42,"CaseSource":7,"PumpCurve":{"Points":[{"Temperature":20,"Duty":5},{"Temperature":60,"Duty":5}]},"CaseFansWhenClosed":3}"#;
        let settings: CoolingSettings = serde_json::from_str(odd).unwrap();
        assert_eq!((settings.preset, settings.case_source), (CoolingPreset::Quiet, CurveSource::Coolant));
        assert!(settings.pump_curve.points.iter().all(|p| p.duty >= PUMP_MINIMUM));
        assert_eq!(settings.pump_curve.points.last().unwrap().duty, 100);
        assert_eq!(settings.case_fans_when_closed, FAN_MINIMUM);
    }

    #[test]
    fn choices_change_what_they_say() {
        let edited = CoolingSettings::default().with_curve(CoolingTarget::RadiatorFans, &FanCurve::new(&[(20, 30), (40, 70)]));
        assert_eq!(edited.preset, CoolingPreset::Custom);
        assert_eq!(edited.radiator_curve.to_string(), "20 °C 30%, 40 °C 70%, 50 °C 100%");
        let card = CoolingSettings::default().with_preset(CoolingPreset::Balanced).with_case_source(CurveSource::GraphicsCard);
        assert_eq!(card.case_curve, preset_curve(CoolingPreset::Balanced, CoolingTarget::CaseFans, CurveSource::GraphicsCard));
        let custom = edited.clone().with_case_source(CurveSource::GraphicsCard);
        assert_eq!(custom.case_curve, preset_curve(CoolingPreset::Quiet, CoolingTarget::CaseFans, CurveSource::GraphicsCard));
        assert_eq!(edited.with_preset(CoolingPreset::Quiet), CoolingSettings::default());
    }

    #[test]
    fn untouched_quiet_curves_from_1_4_move_to_todays() {
        let old = CoolingSettings {
            pump_curve: FanCurve::new(&[(20, 50), (33, 50), (37, 60), (41, 75), (45, 90), (50, 100)]),
            radiator_curve: FanCurve::new(&[(20, 25), (31, 25), (35, 35), (39, 55), (43, 75), (47, 90), (50, 100)]),
            case_curve: FanCurve::new(&[(20, 25), (32, 25), (36, 35), (40, 55), (45, 80), (50, 100)]),
            board_curve: FanCurve::new(&[(20, 25), (50, 25), (65, 35), (75, 55), (83, 71), (90, 100)]),
            preset: CoolingPreset::Custom,
            ..CoolingSettings::default()
        };
        let moved: CoolingSettings = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        let quiet = CoolingSettings::default();
        assert_eq!(
            (&moved.pump_curve, &moved.radiator_curve, &moved.case_curve),
            (&quiet.pump_curve, &quiet.radiator_curve, &quiet.case_curve)
        );
        assert_eq!(moved.board_curve, old.board_curve); // edited, so kept
        let edited = FanCurve::new(&[(20, 55), (40, 70), (50, 100)]);
        assert_eq!(CoolingSettings { pump_curve: edited.clone(), ..old }.normalize().pump_curve, edited);
        assert_eq!(moved.clone().normalize(), moved);
    }

    /// As 1.5.2 writes it.
    const SAVED: &str = r#"{"ControlKraken":true,"ControlCaseFans":true,"Preset":"Custom","PumpCurve":{"Points":[{"Temperature":20,"Duty":30},{"Temperature":36,"Duty":35},{"Temperature":50,"Duty":100}]},"RadiatorCurve":{"Points":[{"Temperature":20,"Duty":25},{"Temperature":50,"Duty":100}]},"CaseCurve":{"Points":[{"Temperature":20,"Duty":25},{"Temperature":85,"Duty":100}]},"ControlBoardFans":true,"BoardCurve":{"Points":[{"Temperature":20,"Duty":25},{"Temperature":90,"Duty":100}]},"BoardIncludeSilent":true,"CaseSource":"GraphicsCard","CaseFansWhenClosed":45}"#;

    #[test]
    fn saved_settings_load_and_are_written_the_same_way() {
        let settings: CoolingSettings = serde_json::from_str(SAVED).unwrap();
        assert!(settings.control_kraken && settings.control_case_fans && settings.control_board_fans && settings.board_include_silent);
        assert_eq!((settings.preset, settings.case_source), (CoolingPreset::Custom, CurveSource::GraphicsCard));
        assert_eq!(settings.pump_curve.points[1], CurvePoint { temperature: 36, duty: 35 });
        assert_eq!(serde_json::to_string(&settings).unwrap(), SAVED);
    }

    #[test]
    fn a_field_that_cannot_be_read_does_not_lose_the_others() {
        let odd = r#"{"ControlKraken":"yes","ControlCaseFans":true,"Preset":"balanced","PumpCurve":7,"RadiatorCurve":{"Points":[{"Temperature":20,"Duty":40},"x",{"Duty":3},{"Temperature":45.0,"Duty":80}]},"CaseSource":1,"Later":{"A":[1]},"CaseFansWhenClosed":null}"#;
        let settings: CoolingSettings = serde_json::from_str(odd).unwrap();
        assert!(!settings.control_kraken && settings.control_case_fans);
        assert_eq!((settings.preset, settings.case_source), (CoolingPreset::Balanced, CurveSource::GraphicsCard));
        assert_eq!(settings.pump_curve, CoolingSettings::default().pump_curve);
        assert_eq!(settings.radiator_curve.to_string(), "20 °C 40%, 45 °C 80%, 50 °C 100%");
        assert_eq!(settings.case_fans_when_closed, 40);
        for text in ["null", "[]", "{}", "3"] {
            assert_eq!(serde_json::from_str::<CoolingSettings>(text).unwrap(), CoolingSettings::default(), "{text}");
        }
    }
}

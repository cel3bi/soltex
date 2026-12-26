//! The tools' part of the app settings, with the JSON names and enum texts the settings file has always had.
//!
//! Every type reads what it can: a value that makes no sense is replaced by its default and never costs the others.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
use windows::core::PCWSTR;

use crate::keys;

/// How a screen is divided for Shift+drag. Off: nothing listens for dragged windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub enum WindowZonesLayout {
    #[default]
    Off,
    TwoColumns,
    ThreeColumns,
    Grid,
    Focus,
}

impl WindowZonesLayout {
    pub const ALL: [Self; 5] = [Self::Off, Self::TwoColumns, Self::ThreeColumns, Self::Grid, Self::Focus];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::TwoColumns => "Two columns",
            Self::ThreeColumns => "Three columns",
            Self::Grid => "Four quarters",
            Self::Focus => "Wide center",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::TwoColumns => "TwoColumns",
            Self::ThreeColumns => "ThreeColumns",
            Self::Grid => "Grid",
            Self::Focus => "Focus",
        }
    }

    /// A name in any case, or its number.
    pub(crate) fn read(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => Self::ALL.get(usize::try_from(number.as_u64()?).ok()?).copied(),
            Value::String(text) => Self::ALL.into_iter().find(|layout| layout.name().eq_ignore_ascii_case(text.trim())),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for WindowZonesLayout {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::read(&Value::deserialize(deserializer)?).unwrap_or_default())
    }
}

/// `from` acts as `to` (virtual-key codes); `to` 0 turns the key off. A row whose target isn't chosen yet has the same
/// key twice and does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct KeyRemap {
    pub from: u16,
    pub to: u16,
}

impl KeyRemap {
    fn read(value: &Value) -> Option<Self> {
        let key = |name: &str| value.get(name).map_or(Some(0), |v| v.as_u64().and_then(|key| u16::try_from(key).ok()));
        Some(Self { from: key("From")?, to: key("To")? })
    }

    pub fn is_chosen(self) -> bool {
        self.from != self.to
    }
}

/// The key remaps, each key once and at most [`KeyRemaps::MOST`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct KeyRemaps(Vec<KeyRemap>);

impl KeyRemaps {
    pub const MOST: usize = 16;

    /// Keeps the remaps of keys in [`keys::KEYS`]; of two for the same key, the first.
    pub fn new(remaps: impl IntoIterator<Item = KeyRemap>) -> Self {
        let mut kept: Vec<KeyRemap> = Vec::new();
        for remap in remaps {
            let known = keys::name(remap.from).is_some() && (remap.to == 0 || keys::name(remap.to).is_some());
            if known && kept.len() < Self::MOST && kept.iter().all(|k| k.from != remap.from) {
                kept.push(remap);
            }
        }
        Self(kept)
    }

    pub(crate) fn read(value: &Value) -> Self {
        Self::new(value.as_array().into_iter().flatten().filter_map(KeyRemap::read))
    }

    pub fn iter(&self) -> impl Iterator<Item = KeyRemap> + '_ {
        self.0.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Another row fits.
    pub fn can_add(&self) -> bool {
        self.0.len() < Self::MOST
    }

    /// With a new row, which does nothing until both its keys are chosen. It starts at the first key no row uses, never at
    /// Ctrl, Alt or Windows: remapping one of those by accident breaks shortcuts everywhere.
    #[must_use]
    pub fn added(mut self) -> Self {
        let free = keys::KEYS.iter().map(|(key, _)| *key).find(|key| !keys::is_modifier(*key) && self.0.iter().all(|r| r.from != *key));
        if let Some(key) = free.filter(|_| self.can_add()) {
            self.0.push(KeyRemap { from: key, to: key });
        }
        self
    }

    /// With the row at `index` changed. Two rows for one key are refused, with what to tell the person.
    pub fn changed(mut self, index: usize, remap: KeyRemap) -> Result<Self, String> {
        if self.0.iter().enumerate().any(|(i, r)| i != index && r.from == remap.from) {
            return Err(format!("{} is already remapped.", keys::name(remap.from).unwrap_or("This key")));
        }
        if let Some(row) = self.0.get_mut(index) {
            *row = remap;
        }
        Ok(Self::new(self.0))
    }

    #[must_use]
    pub fn removed(mut self, index: usize) -> Self {
        if index < self.0.len() {
            self.0.remove(index);
        }
        self
    }
}

impl<'de> Deserialize<'de> for KeyRemaps {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::read(&Value::deserialize(deserializer)?))
    }
}

/// A time of day to the second, written as "07:00:00".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimeOfDay(u32);

const DAY: u32 = 24 * 60 * 60;

impl TimeOfDay {
    pub const LIGHT_FROM: Self = Self(7 * 60 * 60);
    pub const DARK_FROM: Self = Self(19 * 60 * 60);

    /// `None` when the clock never shows that time.
    pub const fn new(hour: u32, minute: u32) -> Option<Self> {
        if hour < 24 && minute < 60 { Some(Self(hour * 3600 + minute * 60)) } else { None }
    }

    pub(crate) const fn from_seconds(seconds: u32) -> Self {
        Self(seconds % DAY)
    }

    /// Every half hour, the times offered in the lists.
    pub fn half_hours() -> impl Iterator<Item = Self> {
        (0..48).map(|slot| Self(slot * 30 * 60))
    }

    /// The nearest half hour's place in [`TimeOfDay::half_hours`].
    pub fn slot(self) -> usize {
        ((self.0 + 15 * 60) / (30 * 60) % 48) as usize
    }

    /// The time the way Windows shows it to this user, such as "7:00 AM" or "07:00".
    pub fn label(self) -> String {
        let time = SYSTEMTIME { wHour: (self.0 / 3600) as u16, wMinute: (self.0 / 60 % 60) as u16, ..SYSTEMTIME::default() };
        let mut buffer = [0_u16; 80];
        let length = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&raw const time), PCWSTR::null(), Some(&mut buffer)) };
        if length > 1 { soltex_win::from_wide(&buffer) } else { format!("{:02}:{:02}", time.wHour, time.wMinute) }
    }

    /// Reads `[0.]hh:mm[:ss[.fraction]]`; anything outside one day is no time of day.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix("0.").unwrap_or(text);
        let mut parts = text.split(':');
        let number =
            |part: &str| (matches!(part.len(), 1 | 2) && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse::<u32>().ok())?;
        let (hour, minute) = (number(parts.next()?)?, number(parts.next()?)?);
        let second = match parts.next() {
            None => 0,
            Some(second) => {
                let (whole, fraction) = second.split_once('.').unwrap_or((second, "0"));
                if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                number(whole)?
            }
        };
        (parts.next().is_none() && hour < 24 && minute < 60 && second < 60).then_some(Self(hour * 3600 + minute * 60 + second))
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}:{:02}", self.0 / 3600, self.0 / 60 % 60, self.0 % 60)
    }
}

impl Serialize for TimeOfDay {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Fails on anything that is no time of day: which default to use depends on the setting.
impl<'de> Deserialize<'de> for TimeOfDay {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        value.as_str().and_then(Self::parse).ok_or_else(|| serde::de::Error::custom("not a time of day"))
    }
}

/// What runs in [`crate::ToolsService`]. Reads and writes its own names in the app's settings object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolsSettings {
    /// Win+Ctrl+T pins the active window on top.
    #[serde(rename = "AlwaysOnTopShortcut")]
    pub always_on_top: bool,
    /// Win+Shift+C picks a color from the screen.
    #[serde(rename = "ColorPickerShortcut")]
    pub color_picker: bool,
    /// Win+Shift+T copies the text in an area of the screen.
    #[serde(rename = "TextExtractorShortcut")]
    pub text_extractor: bool,
    #[serde(rename = "WindowZones")]
    pub zones: WindowZonesLayout,
    #[serde(rename = "KeyRemaps")]
    pub remaps: KeyRemaps,
}

impl Default for ToolsSettings {
    fn default() -> Self {
        Self { always_on_top: true, color_picker: true, text_extractor: true, zones: WindowZonesLayout::Off, remaps: KeyRemaps::default() }
    }
}

impl<'de> Deserialize<'de> for ToolsSettings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let saved = Value::deserialize(deserializer)?;
        let on = |name: &str| saved.get(name).and_then(Value::as_bool).unwrap_or(true);
        Ok(Self {
            always_on_top: on("AlwaysOnTopShortcut"),
            color_picker: on("ColorPickerShortcut"),
            text_extractor: on("TextExtractorShortcut"),
            zones: saved.get("WindowZones").and_then(WindowZonesLayout::read).unwrap_or_default(),
            remaps: saved.get("KeyRemaps").map(KeyRemaps::read).unwrap_or_default(),
        })
    }
}

/// Automatic dark mode: light between `light_from` and `dark_from`. Reads and writes its own names in the app's settings
/// object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DarkModeSettings {
    #[serde(rename = "DarkModeSchedule")]
    pub on: bool,
    #[serde(rename = "LightFrom")]
    pub light_from: TimeOfDay,
    #[serde(rename = "DarkFrom")]
    pub dark_from: TimeOfDay,
}

impl DarkModeSettings {
    /// What to say when both times would be the same: it would be dark all day.
    pub const SAME_TIMES: &'static str = "Light and dark need different times.";

    pub fn with_light_from(self, time: TimeOfDay) -> Result<Self, &'static str> {
        Self { light_from: time, ..self }.checked()
    }

    pub fn with_dark_from(self, time: TimeOfDay) -> Result<Self, &'static str> {
        Self { dark_from: time, ..self }.checked()
    }

    fn checked(self) -> Result<Self, &'static str> {
        if self.light_from == self.dark_from { Err(Self::SAME_TIMES) } else { Ok(self) }
    }

    /// Light mode is wanted at `now`. The light period may run past midnight.
    pub fn light_at(&self, now: TimeOfDay) -> bool {
        if self.light_from <= self.dark_from {
            now >= self.light_from && now < self.dark_from
        } else {
            now >= self.light_from || now < self.dark_from
        }
    }
}

impl Default for DarkModeSettings {
    fn default() -> Self {
        Self { on: false, light_from: TimeOfDay::LIGHT_FROM, dark_from: TimeOfDay::DARK_FROM }
    }
}

impl<'de> Deserialize<'de> for DarkModeSettings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let saved = Value::deserialize(deserializer)?;
        let time = |name: &str| saved.get(name).and_then(Value::as_str).and_then(TimeOfDay::parse);
        Ok(Self {
            on: saved.get("DarkModeSchedule").and_then(Value::as_bool).unwrap_or(false),
            light_from: time("LightFrom").unwrap_or(TimeOfDay::LIGHT_FROM),
            dark_from: time("DarkFrom").unwrap_or(TimeOfDay::DARK_FROM),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools(value: Value) -> ToolsSettings {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_file_from_1_5_loads_and_is_written_the_same() {
        let saved = json!({
            "SchemaVersion": 1, "Theme": "Dark", "AlwaysOnTopShortcut": false, "ColorPickerShortcut": true, "TextExtractorShortcut": false,
            "WindowZones": "ThreeColumns", "KeyRemaps": [{ "From": 20, "To": 27 }, { "From": 19, "To": 0 }],
            "DarkModeSchedule": true, "LightFrom": "06:30:00", "DarkFrom": "21:00:00"
        });
        let read = tools(saved.clone());
        assert_eq!((read.always_on_top, read.color_picker, read.text_extractor), (false, true, false));
        assert_eq!(read.zones, WindowZonesLayout::ThreeColumns);
        let schedule: DarkModeSettings = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!((schedule.on, schedule.light_from), (true, TimeOfDay::new(6, 30).unwrap()));
        for written in [serde_json::to_value(&read).unwrap(), serde_json::to_value(schedule).unwrap()] {
            for (name, value) in written.as_object().unwrap() {
                assert_eq!(value, &saved[name], "{name}");
            }
        }
    }

    #[test]
    fn one_bad_value_costs_only_itself() {
        assert_eq!(tools(json!({})), ToolsSettings::default());
        assert_eq!(tools(json!(null)), ToolsSettings::default());
        let read = tools(json!({
            "AlwaysOnTopShortcut": "no", "ColorPickerShortcut": false, "WindowZones": "Honeycomb",
            "KeyRemaps": [7, { "From": "x" }, { "From": 20, "To": 9999999 }, { "From": 65, "To": 27 }, { "From": 20, "To": 27 }, { "From": 20, "To": 0 }]
        }));
        assert_eq!((read.always_on_top, read.color_picker, read.zones), (true, false, WindowZonesLayout::Off));
        assert_eq!(
            read.remaps.iter().collect::<Vec<_>>(),
            [KeyRemap { from: 20, to: 27 }],
            "unknown keys and a second remap of a key are dropped"
        );
        assert_eq!(tools(json!({ "WindowZones": 3 })).zones, WindowZonesLayout::Grid);
        assert_eq!(tools(json!({ "WindowZones": 9, "KeyRemaps": {} })), ToolsSettings::default());

        let schedule: DarkModeSettings =
            serde_json::from_value(json!({ "DarkModeSchedule": true, "LightFrom": "1.06:00:00", "DarkFrom": "-01:00:00" })).unwrap();
        assert_eq!(schedule, DarkModeSettings { on: true, ..DarkModeSettings::default() });
    }

    #[test]
    fn times_read_and_show() {
        let time = |text| TimeOfDay::parse(text).map(|t| t.to_string());
        assert_eq!(time("07:00:00").as_deref(), Some("07:00:00"));
        assert_eq!(time("0.23:59:59.5000000").as_deref(), Some("23:59:59"));
        assert_eq!(time("7:30").as_deref(), Some("07:30:00"));
        for bad in ["", "24:00:00", "07:60:00", "07", "07:00:00:00", "a:b", "07:00:00.", "+7:00", "007:00"] {
            assert_eq!(time(bad), None, "{bad}");
        }
        assert_eq!(TimeOfDay::half_hours().count(), 48);
        assert!(TimeOfDay::half_hours().enumerate().all(|(slot, time)| time.slot() == slot));
        assert_eq!((TimeOfDay::parse("06:44:00").unwrap().slot(), TimeOfDay::parse("23:50:00").unwrap().slot()), (13, 0));
        assert!(TimeOfDay::new(19, 30).unwrap().label().contains("30"));
        assert!(TimeOfDay::new(24, 0).is_none());
    }

    #[test]
    fn light_by_day_and_across_midnight() {
        let at = |hour, minute| TimeOfDay::new(hour, minute).unwrap();
        let day = DarkModeSettings::default();
        assert!(
            day.light_at(at(12, 0))
                && day.light_at(at(7, 0))
                && !day.light_at(at(20, 0))
                && !day.light_at(at(6, 30))
                && !day.light_at(at(19, 0))
        );
        let night = DarkModeSettings { light_from: at(22, 0), dark_from: at(6, 0), ..day };
        assert!(night.light_at(at(23, 0)) && night.light_at(at(3, 0)) && !night.light_at(at(12, 0)));
        assert_eq!(day.with_light_from(at(19, 0)), Err(DarkModeSettings::SAME_TIMES));
        assert_eq!(day.with_dark_from(at(20, 0)).unwrap().dark_from, at(20, 0));
    }

    #[test]
    fn remaps_are_edited_a_row_at_a_time() {
        let rows = KeyRemaps::default().added();
        assert_eq!(rows.iter().collect::<Vec<_>>(), [KeyRemap { from: 0x14, to: 0x14 }], "a new row starts inactive");
        let rows = rows.changed(0, KeyRemap { from: 0x13, to: 0x91 }).unwrap().added();
        assert!(rows.iter().next().unwrap().is_chosen());
        assert_eq!(rows.clone().changed(1, KeyRemap { from: 0x13, to: 0 }).unwrap_err(), "Pause is already remapped.");
        assert_eq!(rows.clone().removed(0).len(), 1);
        let full = (0..30).fold(rows, |rows, _| rows.added());
        assert!(!full.can_add() && full.len() == KeyRemaps::MOST);
        assert!(full.iter().all(|r| !keys::is_modifier(r.from)));
    }
}

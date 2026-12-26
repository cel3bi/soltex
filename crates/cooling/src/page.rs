//! What the Cooling page says and offers, apart from drawing it.

use std::sync::LazyLock;

use soltex_win::from_wide;
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL, LOCALE_STHOUSAND};
use windows::core::PCWSTR;

use crate::board::{BoardHeader, BoardReading, BoardSample};
use crate::conflicts::{ConflictKind, CoolingConflict};
use crate::curve::{CurveSource, FanCurve};
use crate::fan_controller::{self, FanKind};
use crate::graphics::GraphicsCardReading;
use crate::kraken;
use crate::pipe::HelperState;
use crate::service::{BoardView, ControlState, CoolingSnapshot, FanControllerReading, FanReading, KrakenReading};
use crate::settings::{CoolingSettings, CoolingTarget};

/// Soltex's own version, which the helper that comes with it shares.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Something search finds on the page. `words` are other ways people put it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Topic {
    pub title: &'static str,
    pub anchor: &'static str,
    pub words: &'static str,
}

pub const TOPICS: [Topic; 6] = [
    Topic { title: "Cooling", anchor: "top", words: "fans, fan speed, noise, loud, quiet, temperature" },
    Topic { title: "Pump and radiator fans", anchor: "kraken", words: "Kraken, AIO, liquid, coolant, pump speed, NZXT" },
    Topic { title: "Case fans", anchor: "case", words: "fan controller, RGB & Fan Controller, chassis fans, NZXT" },
    Topic { title: "Fan curves", anchor: "curves", words: "fan curve, preset, quiet, balanced, performance, Fan Control" },
    Topic { title: "Graphics card temperature", anchor: "gpu", words: "GPU, graphics card fans, NVIDIA" },
    Topic {
        title: "Motherboard fans",
        anchor: "board",
        words: "fan headers, CPU fan, chassis fans, BIOS, processor temperature, CPU temperature, fan hub",
    },
];

/// One line under each control, saying what it does.
pub mod descriptions {
    pub const KRAKEN_CONTROL: &str =
        "Soltex stores your curves in the Kraken, so they keep working when Soltex is closed. Off leaves the curves it stored last.";
    pub const CASE_CONTROL: &str =
        "Soltex sets the case fans every two seconds from the temperature below. When Soltex is closed or this is off, they stay at 40%.";
    pub const CASE_SOURCE: &str = "Coolant changes slowly and keeps the fans steady; the graphics card reacts to games sooner.";
    pub const PRESET: &str = "Quiet keeps the lowest speeds longest, Balanced speeds up sooner, Performance starts higher.";
    pub const CURVE: &str =
        "Drag a point to change it. Double-click to add or remove a point. The pump never goes below 30% and fans never below 25%.";
    pub const RESET: &str = "Puts every curve back to the Quiet, Balanced or Performance preset you picked last";
    pub const GRAPHICS_CARD: &str = "Read only. The graphics driver keeps controlling the card's own fans.";
    pub const BOARD_CONTROL: &str = "The Soltex cooling helper sets the motherboard's fan headers from the processor temperature. It is a \
         Windows service that runs as administrator, so turning this on asks for permission once. When it stops, the BIOS takes the fans back.";
    pub const BOARD_SILENT: &str =
        "For fans on a hub or splitter that doesn't report their speed. Leave this off if a pump is plugged into the motherboard.";
    pub const BOARD_HELPER: &str =
        "Installed under Program Files and started with Windows; the BIOS curve applies until it starts. Uninstalling Soltex removes it.";
    pub const NO_KRAKEN: &str = "Soltex controls the NZXT Kraken 2023 over USB, without NZXT software.";
    pub const NO_FAN_CONTROLLER: &str = "Soltex controls the NZXT RGB & Fan Controller and Smart Device V2 over USB.";
}

/// What the page says after something worked.
pub mod notices {
    pub const HELPER_INSTALLED: &str = "Installed the Soltex cooling helper for the motherboard fans.";
    pub const HELPER_REMOVED: &str = "The cooling helper is removed. The BIOS controls the motherboard fans again.";

    pub fn turned_off(task: &str) -> String {
        format!("“{task}” is off. Soltex controls the coolers now.")
    }
}

/// How the user's Windows writes numbers.
struct Numbers {
    decimal: String,
    thousands: String,
}

static NUMBERS: LazyLock<Numbers> = LazyLock::new(|| {
    let ask = |kind, fallback: &str| {
        let mut text = [0; 8];
        // SAFETY: the buffer is passed with its length; no name means the user's own locale.
        let length = unsafe { GetLocaleInfoEx(PCWSTR::null(), kind, Some(&mut text)) };
        if length > 0 { from_wide(&text) } else { fallback.to_owned() }
    };
    Numbers { decimal: ask(LOCALE_SDECIMAL, "."), thousands: ask(LOCALE_STHOUSAND, ",") }
});

impl Numbers {
    fn rpm(&self, rpm: i32) -> String {
        if rpm < 1000 { format!("{rpm} rpm") } else { format!("{}{}{:03} rpm", rpm / 1000, self.thousands, rpm % 1000) }
    }
    fn tenths(&self, value: f64) -> String {
        format!("{value:.1}").replace('.', &self.decimal)
    }
}

/// "1,960 rpm · 50%"
pub fn speed(rpm: i32, duty: i32) -> String {
    format!("{} · {duty}%", NUMBERS.rpm(rpm))
}

/// The line under a control switch; empty while control is off.
pub fn state_text(state: ControlState, device: &str) -> String {
    match state {
        ControlState::Off => String::new(),
        ControlState::Waiting => format!("Waiting: another program sets the {device}. Turn it off above."),
        ControlState::Following => "Following your curves.".into(),
        ControlState::FullSpeed => "Running at full speed for safety. See the message above.".into(),
        ControlState::Failed => "Not following your curves. See the message above.".into(),
    }
}

/// The heading over a conflict's [`CoolingConflict::detail`].
pub fn conflict_heading(conflict: &CoolingConflict) -> String {
    match conflict.kind {
        ConflictKind::ScheduledTask => "Another program sets your coolers".into(),
        ConflictKind::RunningApp => format!("{} is running", conflict.name),
    }
}

/// The temperature to mark on a target's curve; `None` when the one it follows isn't known.
pub fn source_temperature(target: CoolingTarget, settings: &CoolingSettings, shown: &CoolingSnapshot) -> Option<f64> {
    match settings.source_for(target) {
        CurveSource::Coolant => shown.kraken.as_ref()?.coolant,
        CurveSource::GraphicsCard => Some(shown.graphics_card.as_ref()?.temperature),
        CurveSource::Processor => shown.board.reading.as_ref()?.sample.cpu_temperature,
    }
}

/// The curve in words. `curve` is the one being edited.
pub fn curve_text(target: CoolingTarget, settings: &CoolingSettings, curve: &FanCurve) -> String {
    let axis = match settings.source_for(target) {
        CurveSource::Coolant => "coolant temperature",
        CurveSource::GraphicsCard => "graphics card temperature",
        CurveSource::Processor => "processor temperature",
    };
    format!("Follows the {axis}; 100% from {} °C. Points: {curve}.", settings.range_for(target).full_speed)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presence {
    /// Not looked for yet; the values say "Looking…".
    #[default]
    Looking,
    /// The page shows one "not found" row instead of the device's.
    Missing,
    Found,
}

impl Presence {
    fn of(found: bool, searched: bool) -> Self {
        match (found, searched) {
            (true, _) => Self::Found,
            (false, true) => Self::Missing,
            (false, false) => Self::Looking,
        }
    }
}

/// Every value and status line of the page, for one snapshot. An empty note is not shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageText {
    pub kraken: Presence,
    pub kraken_note: String,
    pub coolant: String,
    pub pump: String,
    pub radiator_fans: String,
    pub fan_controller: Presence,
    pub case_note: String,
    /// Fan 1, 2 and 3.
    pub fans: [String; 3],
    pub graphics_name: String,
    pub graphics: String,
    pub helper: String,
    /// What the button that installs the helper says, when it is offered.
    pub helper_button: Option<&'static str>,
    pub helper_removable: bool,
    pub board_note: String,
    /// The processor temperature, once the helper answers.
    pub processor: Option<String>,
    /// Name and value of every motherboard header with a fan.
    pub headers: Vec<(String, String)>,
}

impl PageText {
    /// `helper_included`: this copy of Soltex carries the helper ([`crate::HelperSetup::available`]).
    pub fn new(shown: &CoolingSnapshot, settings: &CoolingSettings, helper_included: bool) -> Self {
        let waiting = if shown.searched { "" } else { "Looking…" };
        let mut text = Self {
            kraken: Presence::of(shown.kraken.is_some(), shown.searched),
            coolant: waiting.into(),
            pump: waiting.into(),
            radiator_fans: waiting.into(),
            fan_controller: Presence::of(shown.fan_controller.is_some(), shown.searched),
            fans: std::array::from_fn(|_| waiting.into()),
            graphics_name: "Graphics card".into(),
            graphics: if shown.searched { "No reading" } else { waiting }.into(),
            ..Self::default()
        };
        if let Some(kraken) = &shown.kraken {
            text.coolant = kraken.coolant.map_or_else(|| "No reading".into(), |c| format!("{} °C", NUMBERS.tenths(c)));
            text.pump = speed(kraken.pump_rpm, kraken.pump_duty);
            text.radiator_fans = speed(kraken.fan_rpm, kraken.fan_duty);
            text.kraken_note = state_text(kraken.state, "Kraken");
        }
        if let Some(controller) = &shown.fan_controller {
            text.fans = controller.fans.map(|fan| if fan.kind == FanKind::None { "No fan".into() } else { speed(fan.rpm, fan.duty) });
            text.case_note = state_text(controller.state, "case fans");
        }
        if let Some(card) = &shown.graphics_card {
            let fans = match (card.fan_rpm, card.fan_percent) {
                (Some(rpm), _) => format!(" · fans {}", NUMBERS.rpm(rpm)),
                (None, Some(percent)) => format!(" · fans {percent}%"),
                (None, None) => String::new(),
            };
            text.graphics_name.clone_from(&card.name);
            text.graphics = format!("{:.0} °C{fans}", card.temperature);
        }
        text.describe_board(&shown.board, settings, helper_included);
        text
    }

    fn describe_board(&mut self, board: &BoardView, settings: &CoolingSettings, helper_included: bool) {
        let older = board.reading.as_ref().map(|r| r.helper_version.as_str()).filter(|version| *version != VERSION);
        let (state, button) = match board.state {
            HelperState::Running => match older {
                Some(version) => (format!("Running an older version ({version}). Update it to match Soltex."), Some("Reinstall helper")),
                None => ("Running.".into(), None),
            },
            HelperState::NotAnswering => {
                ("Installed, but not answering. It may be starting; reinstalling it starts it again.".into(), Some("Reinstall helper"))
            }
            HelperState::NotInstalled if helper_included => ("Not installed.".into(), Some("Install helper")),
            HelperState::NotInstalled => ("Not included in this copy of Soltex.".into(), None),
        };
        self.helper = state;
        self.helper_button = button.filter(|_| helper_included);
        self.helper_removable = board.state != HelperState::NotInstalled;
        let Some(reading) = &board.reading else { return };
        let shown: Vec<&BoardHeader> = reading.sample.headers.iter().filter(|h| h.rpm > 0 || h.managed).collect();
        self.board_note = if reading.sample.headers.is_empty() && !reading.problems.is_empty() {
            // The board couldn't be read, and the problems say why.
            String::new()
        } else if shown.is_empty() && !settings.board_include_silent {
            "No fan is turning on the motherboard's headers, so there is nothing for the helper to drive.".into()
        } else if reading.full_speed {
            state_text(ControlState::FullSpeed, "motherboard fans")
        } else if reading.following {
            state_text(ControlState::Following, "motherboard fans")
        } else {
            String::new()
        };
        self.processor = Some(reading.sample.cpu_temperature.map_or_else(|| "No reading".into(), |c| format!("{c:.0} °C")));
        let value = |h: &BoardHeader| {
            let duty = h.duty.map(|duty| format!(" · {duty}%")).unwrap_or_default();
            format!("{}{duty}{}", NUMBERS.rpm(h.rpm), if h.managed { "" } else { " · BIOS" })
        };
        self.headers = shown.into_iter().map(|h| (h.name.clone(), value(h))).collect();
    }
}

/// Made-up readings for pictures of the page: both NZXT devices and a graphics card at idle.
pub fn preview(settings: &CoolingSettings) -> CoolingSnapshot {
    let state = |on| if on { ControlState::Following } else { ControlState::Off };
    let fan = |kind, rpm| FanReading { kind, rpm, duty: 25 };
    let header = |id: &str, name: &str, rpm, duty| BoardHeader {
        id: id.into(),
        name: name.into(),
        rpm,
        duty: Some(duty),
        controllable: true,
        is_pump: false,
        managed: settings.control_board_fans,
    };
    CoolingSnapshot {
        searched: true,
        kraken: Some(KrakenReading {
            name: kraken::NAME.into(),
            firmware: "2.0".into(),
            coolant: Some(30.8),
            pump_rpm: 1960,
            pump_duty: 50,
            fan_rpm: 690,
            fan_duty: 25,
            state: state(settings.control_kraken),
        }),
        fan_controller: Some(FanControllerReading {
            name: fan_controller::NAME.into(),
            firmware: "1.7".into(),
            fans: [fan(FanKind::Pwm, 575), fan(FanKind::Pwm, 579), fan(FanKind::None, 0)],
            state: state(settings.control_case_fans),
            source_temperature: Some(30.8),
        }),
        graphics_card: Some(GraphicsCardReading {
            name: "NVIDIA GeForce RTX 4090".into(),
            temperature: 38.0,
            fan_percent: Some(0),
            fan_rpm: Some(0),
        }),
        conflicts: vec![],
        problems: vec![],
        board: BoardView {
            state: HelperState::Running,
            reading: Some(BoardReading {
                sample: BoardSample {
                    board: "ASUS PRIME Z790-P".into(),
                    chip: Some("Nuvoton NCT6798D".into()),
                    cpu_temperature: Some(41.0),
                    headers: vec![header("fan1", "CPU Fan", 1020, 35), header("fan2", "Chassis Fan #1", 760, 30)],
                },
                following: settings.control_board_fans,
                full_speed: false,
                helper_version: VERSION.into(),
                problems: vec![],
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_follow_the_users_format() {
        let german = Numbers { decimal: ",".into(), thousands: ".".into() };
        assert_eq!(german.rpm(1960), "1.960 rpm");
        assert_eq!(german.rpm(12_005), "12.005 rpm");
        assert_eq!(german.rpm(575), "575 rpm");
        assert_eq!(german.tenths(30.84), "30,8");
    }

    #[test]
    fn before_the_first_read_the_page_says_it_is_looking() {
        let text = PageText::new(&CoolingSnapshot::default(), &CoolingSettings::default(), true);
        assert_eq!((text.kraken, text.fan_controller), (Presence::Looking, Presence::Looking));
        assert!([&text.coolant, &text.pump, &text.fans[2], &text.graphics].iter().all(|t| *t == "Looking…"));
        assert_eq!((text.helper.as_str(), text.helper_button, text.helper_removable), ("Not installed.", Some("Install helper"), false));
        let nothing = PageText::new(&CoolingSnapshot { searched: true, ..Default::default() }, &CoolingSettings::default(), false);
        assert_eq!((nothing.kraken, nothing.fan_controller), (Presence::Missing, Presence::Missing));
        assert_eq!((nothing.graphics.as_str(), nothing.helper_button), ("No reading", None));
        assert_eq!(nothing.helper, "Not included in this copy of Soltex.");
    }

    #[test]
    fn readings_are_written_out() {
        let settings = CoolingSettings { control_kraken: true, ..CoolingSettings::default() };
        let mut shown = preview(&settings);
        let text = PageText::new(&shown, &settings, true);
        assert_eq!(text.coolant, format!("{} °C", NUMBERS.tenths(30.8)));
        assert_eq!(text.pump, speed(1960, 50));
        assert_eq!(text.fans, ["575 rpm · 25%", "579 rpm · 25%", "No fan"]);
        assert_eq!((text.kraken_note.as_str(), text.case_note.as_str()), ("Following your curves.", ""));
        assert_eq!(text.graphics, "38 °C · fans 0 rpm");
        assert_eq!((text.helper.as_str(), text.helper_button, text.helper_removable), ("Running.", None, true));
        assert_eq!(text.processor.as_deref(), Some("41 °C"));
        assert_eq!(text.headers[1], ("Chassis Fan #1".into(), "760 rpm · 30% · BIOS".into()));

        shown.kraken.as_mut().unwrap().state = ControlState::Waiting;
        shown.kraken.as_mut().unwrap().coolant = None;
        shown.graphics_card.as_mut().unwrap().fan_rpm = None;
        let text = PageText::new(&shown, &settings, true);
        assert_eq!(text.kraken_note, "Waiting: another program sets the Kraken. Turn it off above.");
        assert_eq!((text.coolant.as_str(), text.graphics.as_str()), ("No reading", "38 °C · fans 0%"));
    }

    #[test]
    fn the_helpers_state_is_explained() {
        let mut settings = CoolingSettings { control_board_fans: true, ..CoolingSettings::default() };
        let mut shown = preview(&settings);
        assert_eq!(PageText::new(&shown, &settings, true).board_note, "Following your curves.");
        let reading = shown.board.reading.as_mut().unwrap();
        reading.helper_version = "1.5.2".into();
        reading.sample.headers.iter_mut().for_each(|h| (h.rpm, h.managed) = (0, false));
        let text = PageText::new(&shown, &settings, true);
        assert_eq!(text.helper, "Running an older version (1.5.2). Update it to match Soltex.");
        assert_eq!(text.helper_button, Some("Reinstall helper"));
        assert!(text.board_note.starts_with("No fan is turning on the motherboard's headers") && text.headers.is_empty());
        settings.board_include_silent = true;
        assert_eq!(PageText::new(&shown, &settings, true).board_note, "Following your curves.");
        let reading = shown.board.reading.as_mut().unwrap();
        reading.sample = BoardSample::default();
        reading.problems = vec!["PawnIO isn't running.".into()];
        assert_eq!(PageText::new(&shown, &CoolingSettings::default(), true).board_note, "");
        shown.board = BoardView { state: HelperState::NotAnswering, reading: None };
        let text = PageText::new(&shown, &settings, true);
        assert!(text.helper.starts_with("Installed, but not answering.") && text.helper_removable && text.processor.is_none());
    }

    #[test]
    fn each_curve_marks_the_temperature_it_follows() {
        let coolant = CoolingSettings::default();
        let card = coolant.clone().with_case_source(CurveSource::GraphicsCard);
        let mut shown = preview(&coolant);
        assert_eq!(source_temperature(CoolingTarget::Pump, &card, &shown), Some(30.8));
        assert_eq!(source_temperature(CoolingTarget::CaseFans, &coolant, &shown), Some(30.8));
        assert_eq!(source_temperature(CoolingTarget::CaseFans, &card, &shown), Some(38.0));
        assert_eq!(source_temperature(CoolingTarget::BoardFans, &card, &shown), Some(41.0));
        shown.graphics_card = None;
        assert_eq!(source_temperature(CoolingTarget::CaseFans, &card, &shown), None, "The coolant was marked on the graphics card's axis.");
        assert_eq!(
            curve_text(CoolingTarget::CaseFans, &card, &FanCurve::new(&[(20, 25), (85, 100)])),
            "Follows the graphics card temperature; 100% from 85 °C. Points: 20 °C 25%, 85 °C 100%."
        );
    }
}

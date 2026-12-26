//! The settings in the registry, and the report.
//!
//! | Value | |
//! |---|---|
//! | `Look`, `Color`, `Line` | The look of every taskbar without one of its own: 0 Windows' own, 1 clear, 2 solid, 3 acrylic, 4 blurred; 0xAARRGGBB; the thin line above it shown or not. |
//! | `Taskbars` | Looks of single taskbars, `hwnd=<n>;look=<n>;color=<n>;line=<0\|1>` each. |
//! | `Styles` | The style rules, one per line. |
//! | `Request` | A number for this change, repeated in the report that covers it. |
//! | `Owner`, `OwnerStart` | The app's process and when it started. Once that process has ended, every taskbar shows the look in `RestLook`, `RestColor`, `RestLine`, until the settings name another. |
//!
//! The report is `Status`, written last after `Targets`, `HelperVersion` and `HelperProcess`.

use soltex_win::registry::{self, Hive, Value};

use crate::config;
use crate::log::log;

/// 5 counts the taskbar windows that showed their own look (`windows=` in `Status`).
const HELPER_VERSION: u32 = 5;
const MOST_TASKBARS: usize = 16;
const MOST_TASKBARS_TEXT: usize = 32 * 1024;
const MOST_RULES: usize = 48;
const MOST_ANCHORS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Windows = 0,
    Clear = 1,
    Opaque = 2,
    Acrylic = 3,
    Blur = 4,
}

impl Kind {
    fn from_number(number: u64) -> Option<Self> {
        [Self::Windows, Self::Clear, Self::Opaque, Self::Acrylic, Self::Blur].into_iter().find(|kind| *kind as u64 == number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub kind: Kind,
    /// 0xAARRGGBB
    pub color: u32,
    pub line: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self { kind: Kind::Windows, color: 0, line: true }
    }
}

/// The app that owns the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Owner {
    /// 0 for none.
    pub process: u32,
    /// Its creation time as a FILETIME, 0 when not given.
    pub start: u64,
}

fn number(name: &str) -> Option<u32> {
    registry::read_u32(Hive::CurrentUser, &config::current().key, name)
}

fn lines(name: &str) -> Vec<String> {
    match registry::read(Hive::CurrentUser, &config::current().key, name) {
        Ok(Some(Value::Multi(lines))) => lines,
        _ => Vec::new(),
    }
}

fn look(kind: &str, color: &str, line: &str) -> Look {
    Look {
        kind: number(kind).and_then(|kind| Kind::from_number(kind.into())).unwrap_or_default(),
        color: number(color).unwrap_or(0),
        line: number(line) != Some(0),
    }
}

/// The look of every taskbar without one of its own.
pub fn global_look() -> Look {
    look("Look", "Color", "Line")
}

/// The look without the app.
pub fn resting_look() -> Look {
    look("RestLook", "RestColor", "RestLine")
}

pub fn request() -> u32 {
    number("Request").unwrap_or(0)
}

pub fn owner() -> Owner {
    let Some(process) = number("Owner") else { return Owner::default() };
    let start = match registry::read(Hive::CurrentUser, &config::current().key, "OwnerStart") {
        Ok(Some(Value::Qword(start))) => start,
        _ => 0,
    };
    Owner { process, start }
}

/// Windows' own solid taskbar colour for the current theme.
pub fn theme_color() -> u32 {
    let light =
        registry::read_u32(Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme");
    if light.unwrap_or(0) != 0 { 0xFFF3_F3F3 } else { 0xFF20_2020 }
}

/// The looks of single taskbars.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TaskbarLooks {
    /// The low 32 bits of the window handle, which are all it has, and the look.
    pub list: Vec<(u32, Look)>,
    /// Differs whenever the value does.
    pub key: u64,
}

impl TaskbarLooks {
    pub fn read() -> Self {
        Self::parse(&lines("Taskbars"))
    }

    fn parse(lines: &[String]) -> Self {
        let mut looks = Self::default();
        if lines.iter().map(|line| line.len() + 1).sum::<usize>() > MOST_TASKBARS_TEXT {
            return looks;
        }
        for line in lines {
            // FNV-1a
            looks.key = line
                .bytes()
                .chain([0])
                .fold(looks.key ^ 0xCBF2_9CE4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3));
            match parse_taskbar(line) {
                None => log!("ignored taskbar entry: {line}"),
                // The first entry for a window counts.
                Some((window, _)) if looks.list.iter().any(|(known, _)| *known == window) => {}
                Some(entry) if looks.list.len() < MOST_TASKBARS => looks.list.push(entry),
                Some(_) => {}
            }
        }
        looks
    }

    pub fn get(&self, window: isize) -> Option<Look> {
        self.list.iter().find(|(known, _)| *known == window as u32).map(|(_, look)| *look)
    }
}

/// `None` when one of the four fields is missing or no number in its range. Unknown fields are ignored.
fn parse_taskbar(entry: &str) -> Option<(u32, Look)> {
    let (mut window, mut kind, mut color, mut line) = (None, None, None, None);
    for (name, value) in entry.split(';').filter_map(|field| field.split_once('=')) {
        let digits = |value: &str| value.bytes().all(|byte| byte.is_ascii_digit()).then(|| value.parse::<u64>().ok()).flatten();
        match name {
            // Written signed or unsigned, in 32 bits or sign-extended to 64.
            "hwnd" => {
                let handle = match value.strip_prefix('-') {
                    Some(value) => digits(value).filter(|n| *n <= 0x8000_0000)?.wrapping_neg(),
                    None => digits(value).filter(|n| matches!(n >> 32, 0 | 0xFFFF_FFFF))?,
                };
                window = Some(handle as u32).filter(|window| *window != 0);
            }
            "look" => kind = Some(Kind::from_number(digits(value)?)?),
            "color" => color = Some(u32::try_from(digits(value)?).ok()?),
            "line" => line = Some(digits(value).filter(|n| *n <= 1)? != 0),
            _ => {}
        }
    }
    Some((window?, Look { kind: kind?, color: color?, line: line? }))
}

/// One style rule. A text left empty matches anything, but a rule has a type or a name.
#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    pub type_name: Box<[u16]>,
    pub name: Box<[u16]>,
    /// Where in [`Rules::anchors`] the type is that the element has to be inside of.
    pub anchor: Option<usize>,
    pub property: String,
    pub value: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub list: Vec<Rule>,
    pub anchors: Vec<Box<[u16]>>,
}

impl Rules {
    pub fn read_lines() -> Vec<String> {
        lines("Styles")
    }

    pub fn parse(lines: &[String]) -> Self {
        let mut rules = Self::default();
        for line in lines {
            if rules.list.len() == MOST_RULES {
                break;
            }
            if rules.add(line).is_none() {
                log!("ignored style rule: {line}");
            }
        }
        rules
    }

    fn add(&mut self, line: &str) -> Option<()> {
        // The value may hold a '|' itself.
        let fields: Vec<&str> = line.splitn(5, '|').collect();
        let &[under, type_name, name, property, value] = fields.as_slice() else { return None };
        let fits = [under, type_name, name, property, value]
            .iter()
            .zip([128, 128, 96, 96, 192])
            .all(|(text, most)| text.encode_utf16().count() < most);
        if !fits || (type_name.is_empty() && name.is_empty()) || property.is_empty() {
            return None;
        }
        let units = |text: &str| text.encode_utf16().collect::<Box<[u16]>>();
        let anchor = if under.is_empty() {
            None
        } else {
            let under = units(under);
            Some(match self.anchors.iter().position(|anchor| *anchor == under) {
                Some(known) => known,
                None if self.anchors.len() < MOST_ANCHORS => {
                    self.anchors.push(under);
                    self.anchors.len() - 1
                }
                None => return None,
            })
        };
        self.list.push(Rule { type_name: units(type_name), name: units(name), anchor, property: property.into(), value: value.into() });
        Some(())
    }
}

/// What the report says about the elements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Background rectangles found, those that show what was asked, and those that show their own taskbar's look.
    pub targets: usize,
    pub applied: usize,
    pub mapped: usize,
    /// Taskbar windows that show their own look.
    pub windows: usize,
    /// The first problem with a rectangle.
    pub result: i32,
    /// Elements that match a rule, and those that were changed.
    pub styled: usize,
    pub style_applied: usize,
    pub style_result: i32,
}

pub fn write_report(counts: Counts, look: Kind, request: u32, resting: bool) {
    write("Targets", &Value::Dword(counts.targets as u32));
    write("HelperVersion", &Value::Dword(HELPER_VERSION));
    write("HelperProcess", &Value::Dword(std::process::id()));
    write("Status", &Value::Text(report(counts, look, request, resting)));
}

fn report(counts: Counts, look: Kind, request: u32, resting: bool) -> String {
    let Counts { targets, applied, mapped, windows, result, styled, style_applied, style_result } = counts;
    format!(
        "targets={targets} applied={applied} look={} hr=0x{result:08X} styled={styled} styleApplied={style_applied} styleHr=0x{style_result:08X} request={request} mapped={mapped} resting={} windows={windows}",
        look as u32,
        u8::from(resting),
    )
}

/// The helper could not start; the app reads this while it waits.
pub fn write_failure(result: i32) {
    write("Status", &Value::Text(format!("targets=0 applied=0 look=0 hr=0x{result:08X}")));
}

fn write(name: &str, value: &Value) {
    let _ = registry::write(Hive::CurrentUser, &config::current().key, name, value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lines: &[&str]) -> TaskbarLooks {
        TaskbarLooks::parse(&lines.iter().map(|line| (*line).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn taskbar_entries() {
        let blue = Look { kind: Kind::Opaque, color: 0xFF00_00FF, line: false };
        let looks = parse(&[
            "hwnd=abc;look=1;color=0;line=1",
            "hwnd=7;look=9;color=0;line=1",
            "hwnd=7;look=1;color=0",
            "hwnd=0;look=1;color=0;line=1",
            "hwnd=7;look=1;color=4294967296;line=1",
            "hwnd=7;look=1;color=+1;line=1",
            "hwnd=7;look=1;color=;line=1",
            "hwnd=8589934592;look=1;color=0;line=1",
            "garbage",
            "",
            "hwnd=65744;look=2;color=4278190335;line=0;later=1",
            "hwnd=65744;look=1;color=0;line=1",
            "hwnd=-5;look=2;color=4278190335;line=0",
        ]);
        assert_eq!(looks.list, [(65_744, blue), (0xFFFF_FFFB, blue)]);
        assert_eq!(looks.get(65_744), Some(blue));
        assert_eq!(looks.get(-5), Some(blue));
        assert_eq!(looks.get(7), None);
        assert_eq!(parse(&["hwnd=18446744073709551611;look=0;color=0;line=1"]).get(-5), Some(Look::default()));
        assert_ne!(looks.key, parse(&["hwnd=65744;look=2;color=4278190335;line=0"]).key);
        assert_eq!(parse(&[]), TaskbarLooks::default());
        let many: Vec<String> = (1..100).map(|n| format!("hwnd={n};look=1;color=0;line=1")).collect();
        assert_eq!(TaskbarLooks::parse(&many).list.len(), MOST_TASKBARS);
        assert_eq!(TaskbarLooks::parse(&vec!["x".repeat(1000); 40]), TaskbarLooks::default());
    }

    #[test]
    fn style_rules() {
        let lines = |lines: &[&str]| lines.iter().map(|line| (*line).to_owned()).collect::<Vec<_>>();
        let rules = Rules::parse(&lines(&[
            "A.Under|A.Type|Name|Owner.Prop|a|b",
            "|A.Type||Owner.Prop|",
            "A.Under||Name|Owner.Prop|1",
            "A.Under|||Owner.Prop|1",
            "|A.Type|||1",
            "too|few|fields",
        ]));
        assert_eq!(rules.list.len(), 3);
        assert_eq!(rules.anchors.len(), 1);
        assert_eq!((rules.list[0].anchor, rules.list[1].anchor, rules.list[2].anchor), (Some(0), None, Some(0)));
        assert_eq!((rules.list[0].property.as_str(), rules.list[0].value.as_str()), ("Owner.Prop", "a|b"));
        assert_eq!(Rules::parse(&lines(&[&format!("|{}||P|1", "x".repeat(128))])).list, []);
        assert_eq!(Rules::parse(&vec!["|T||P|1".to_owned(); 60]).list.len(), MOST_RULES);
        let anchors: Vec<String> = (0..20).map(|n| format!("U{n}|T||P|1")).collect();
        assert_eq!(Rules::parse(&anchors).list.len(), MOST_ANCHORS);
    }

    #[test]
    fn the_report_in_the_registry() {
        let counts = Counts { targets: 8, applied: 8, mapped: 6, windows: 3, style_result: 0x8007_0057_u32 as i32, ..Default::default() };
        assert_eq!(
            report(counts, Kind::Acrylic, 1_072_043_220, false),
            "targets=8 applied=8 look=3 hr=0x00000000 styled=0 styleApplied=0 styleHr=0x80070057 request=1072043220 mapped=6 resting=0 windows=3"
        );
    }
}

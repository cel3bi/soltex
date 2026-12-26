//! Every colour Vigil draws with.

use crate::config::VigilConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const BLACK: Self = Self(0, 0, 0);
    pub const WHITE: Self = Self(255, 255, 255);

    const fn hex(value: u32) -> Self {
        Self((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }

    /// `#RRGGBB`, with or without the `#`.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.trim().trim_start_matches('#');
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok().map(Self::hex)
    }

    /// `t` of the way to another colour.
    pub fn mix(self, other: Self, t: f64) -> Self {
        let one = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round_ties_even() as u8;
        Self(one(self.0, other.0), one(self.1, other.1), one(self.2, other.2))
    }

    /// WCAG contrast, 1 to 21.
    pub fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn luminance(self) -> f64 {
        let one = |value: u8| {
            let s = f64::from(value) / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * one(self.0) + 0.7152 * one(self.1) + 0.0722 * one(self.2)
    }

    /// Mixed with another until it has this contrast against a third.
    fn until(self, towards: Self, against: Self, contrast: f64) -> Self {
        (0..50).map(|step| self.mix(towards, f64::from(step) * 0.02)).find(|colour| colour.contrast(against) >= contrast).unwrap_or(towards)
    }
}

impl std::fmt::Display for Rgb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.0, self.1, self.2)
    }
}

/// A colour preset: one accent over a set of near-black greys. Everything else is worked out from these.
#[derive(Debug, PartialEq, Eq)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub accent: Rgb,
    pub board: Rgb,
    pub surface: Rgb,
    pub input: Rgb,
    pub edge: Rgb,
}

const fn theme(id: &'static str, name: &'static str, accent: u32, board: u32, surface: u32, input: u32, edge: u32) -> Theme {
    Theme {
        id,
        name,
        accent: Rgb::hex(accent),
        board: Rgb::hex(board),
        surface: Rgb::hex(surface),
        input: Rgb::hex(input),
        edge: Rgb::hex(edge),
    }
}

/// The first is the usual one.
pub static THEMES: [Theme; 6] = [
    theme("vigil", "Vigil", 0x4EC9B0, 0x181818, 0x1F1F1F, 0x313131, 0x3C3C3C),
    theme("harbor", "Harbor", 0x7FB2E5, 0x15181C, 0x1B1F24, 0x2A3038, 0x38404A),
    theme("ember", "Ember", 0xE0A066, 0x1A1715, 0x211D1A, 0x332D28, 0x423A33),
    theme("fern", "Fern", 0x9CC27A, 0x161915, 0x1C201B, 0x2B312A, 0x394137),
    theme("plum", "Plum", 0xC3A1DC, 0x191619, 0x201C21, 0x312B33, 0x403843),
    theme("graphite", "Graphite", 0xC9CDD2, 0x161718, 0x1D1E20, 0x2D2F32, 0x3B3D41),
];

/// The alarm is red unless the owner picks another colour. These are the ones on offer.
pub const ALARM_COLORS: [(&str, Rgb); 7] = [
    ("Red", Rgb::hex(0xB42318)),
    ("Orange", Rgb::hex(0xA8480C)),
    ("Blue", Rgb::hex(0x1D4F9E)),
    ("Purple", Rgb::hex(0x6B35A8)),
    ("Pink", Rgb::hex(0xB0286E)),
    ("Green", Rgb::hex(0x1F6F3A)),
    ("Yellow", Rgb::hex(0xF2C230)),
];

pub fn find(id: &str) -> Option<&'static Theme> {
    THEMES.iter().find(|theme| theme.id.eq_ignore_ascii_case(id))
}

/// Every colour for one set of appearance settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub board: Rgb,
    pub surface: Rgb,
    pub input: Rgb,
    pub edge: Rgb,
    pub ink: Rgb,
    pub ink_bright: Rgb,
    pub ink_muted: Rgb,
    pub accent: Rgb,
    /// White text can go on it.
    pub accent_strong: Rgb,
    pub alarm: Rgb,
    pub alarm_hot: Rgb,
    pub error_text: Rgb,
}

impl Palette {
    pub fn of(config: &VigilConfig) -> Self {
        let theme = find(&config.theme).unwrap_or(&THEMES[0]);
        let picked = |colour: &Option<String>| colour.as_deref().and_then(Rgb::parse);
        let accent = picked(&config.accent).map_or(theme.accent, |own| own.until(Rgb::WHITE, theme.input, 3.0));
        let usual = ALARM_COLORS[0].1;
        let alarm = picked(&config.alarm_color).unwrap_or(usual);
        let alarm_hot = picked(&config.flash_color).unwrap_or_else(|| {
            if alarm == usual {
                Rgb::hex(0xE0382B)
            } else {
                alarm.mix(if Rgb::WHITE.contrast(alarm) < 3.0 { Rgb::BLACK } else { Rgb::WHITE }, 0.18)
            }
        });
        Self {
            board: if config.black_background { Rgb::BLACK } else { theme.board },
            surface: theme.surface,
            input: theme.input,
            edge: theme.edge,
            ink: Rgb::hex(0xCCCCCC),
            ink_bright: Rgb::WHITE,
            ink_muted: Rgb::hex(0x9D9D9D),
            accent,
            accent_strong: accent.until(Rgb::BLACK, Rgb::WHITE, 4.6),
            alarm,
            alarm_hot,
            error_text: Rgb::hex(0xF14C4C),
        }
    }

    /// The words of the alarm need a dark panel under them: white alone couldn't be read on these colours, or on a picture.
    pub fn needs_panel(config: &VigilConfig, on_a_picture: bool) -> bool {
        let palette = Self::of(config);
        on_a_picture || Rgb::WHITE.contrast(palette.alarm) < 4.5 || config.alarm_flash && Rgb::WHITE.contrast(palette.alarm_hot) < 3.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_can_be_read_whatever_the_accent() {
        for theme in &THEMES {
            for accent in [None, Some("#000000"), Some("#FFFFFF"), Some("#FFEE00"), Some("#0000FF"), Some("#1F1F1F")] {
                for black_background in [false, true] {
                    for (name, alarm) in ALARM_COLORS {
                        let config = VigilConfig {
                            theme: theme.id.into(),
                            accent: accent.map(str::to_owned),
                            black_background,
                            alarm_color: Some(alarm.to_string()),
                            ..Default::default()
                        };
                        let p = Palette::of(&config);
                        let what = format!("{} {accent:?} {black_background} {name}", theme.id);
                        for back in [p.board, p.surface] {
                            assert!(p.ink.contrast(back) >= 7.0, "{what}");
                            assert!(p.ink_muted.contrast(back) >= 4.5, "{what}");
                            assert!(p.error_text.contrast(back) >= 4.5, "{what}");
                            assert!(p.accent.contrast(back) >= 3.0, "{what}");
                        }
                        assert!(p.accent.contrast(p.input) >= 3.0, "{what}");
                        assert!(Rgb::WHITE.contrast(p.accent_strong) >= 4.5, "{what}");
                        // Either white can be read on the alarm, or there's a dark panel under it.
                        assert!(
                            Rgb::WHITE.contrast(p.alarm) >= 4.5 && Rgb::WHITE.contrast(p.alarm_hot) >= 3.0
                                || Palette::needs_panel(&config, false),
                            "{what}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn words_on_the_alarm_can_always_be_read() {
        let red = Some("#B42318");
        let cases = [(red, None, false), (Some("#1D4F9E"), None, false), (Some("#FFEE00"), None, true), (Some("#FFFFFF"), None, true)];
        for (alarm, flash, panel) in cases.into_iter().chain([(red, Some("#FFEE00"), true)]) {
            let [alarm_color, flash_color] = [alarm, flash].map(|colour| colour.map(str::to_owned));
            assert_eq!(Palette::needs_panel(&VigilConfig { alarm_color, flash_color, ..Default::default() }, false), panel, "{alarm:?}");
        }
    }

    #[test]
    fn the_alarm_is_the_red_it_always_was() {
        let p = Palette::of(&VigilConfig::default());
        assert_eq!((p.alarm, p.alarm_hot), (Rgb(0xB4, 0x23, 0x18), Rgb(0xE0, 0x38, 0x2B)));
        assert_eq!((p.board, p.accent), (Rgb(0x18, 0x18, 0x18), Rgb(0x4E, 0xC9, 0xB0)));
    }

    #[test]
    fn colours_typed_in() {
        for fine in ["#4EC9B0", "4ec9b0", " #4EC9B0 "] {
            assert_eq!(Rgb::parse(fine), Some(Rgb(0x4E, 0xC9, 0xB0)));
        }
        for bad in ["", "#FFF", "#GGGGGG", "rebecca", "-12345", "+12345"] {
            assert_eq!(Rgb::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_are_unique() {
        for (index, theme) in THEMES.iter().enumerate() {
            assert!(THEMES[index + 1..].iter().all(|other| other.id != theme.id && other.name != theme.name));
        }
    }
}

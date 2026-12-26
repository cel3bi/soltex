//! The words and choices shown on the Taskbar page.

use std::collections::BTreeMap;

use crate::model::{TaskbarLookKind, TaskbarState, TaskbarStateLook};

/// A state as the page shows it.
#[derive(Debug, PartialEq)]
pub struct StateInfo {
    pub state: TaskbarState,
    pub title: &'static str,
    pub search_title: &'static str,
    /// When the look is used.
    pub description: &'static str,
    /// The accessible name of the row's switch. Desktop has none: its look always applies.
    pub switch_name: Option<&'static str>,
    pub synonyms: &'static [&'static str],
}

/// The rows of the taskbar look, in page order.
pub const STATES: [StateInfo; 7] = [
    StateInfo {
        state: TaskbarState::Desktop,
        title: "Desktop",
        search_title: "Taskbar look on the desktop",
        description: "Used when no other look applies.",
        switch_name: None,
        synonyms: &["background", "desktop", "transparent", "translucent"],
    },
    StateInfo {
        state: TaskbarState::VisibleWindow,
        title: "Window visible",
        search_title: "Taskbar when a window is visible",
        description: "Used while a window is open on the taskbar's display.",
        switch_name: Some("Change the look when a window is visible"),
        synonyms: &["open window", "visible", "dynamic"],
    },
    StateInfo {
        state: TaskbarState::MaximizedWindow,
        title: "Window maximized",
        search_title: "Taskbar when a window is maximized",
        description: "Used while a window is maximized on the taskbar's display.",
        switch_name: Some("Change the look when a window is maximized"),
        synonyms: &["maximised", "full screen", "dynamic"],
    },
    StateInfo {
        state: TaskbarState::StartOpen,
        title: "Start open",
        search_title: "Taskbar when Start is open",
        description: "Used while Start is open on the taskbar's display.",
        switch_name: Some("Change the look when Start is open"),
        synonyms: &["start menu", "dynamic"],
    },
    StateInfo {
        state: TaskbarState::SearchOpen,
        title: "Search open",
        search_title: "Taskbar when Search is open",
        description: "Used while Search is open on the taskbar's display.",
        switch_name: Some("Change the look when Search is open"),
        synonyms: &["search box", "windows search", "dynamic"],
    },
    StateInfo {
        state: TaskbarState::TaskViewOpen,
        title: "Task View open",
        search_title: "Taskbar when Task View is open",
        description: "Used on every display while Task View is open.",
        switch_name: Some("Change the look when Task View is open"),
        synonyms: &["task view", "virtual desktops", "win+tab"],
    },
    StateInfo {
        state: TaskbarState::BatterySaver,
        title: "Battery saver",
        search_title: "Taskbar in battery saver",
        description: "Used on every display while battery saver is on, unless Start, Search or Task View is open.",
        switch_name: Some("Change the look in battery saver"),
        synonyms: &["battery saver", "energy saver", "power saving"],
    },
];

/// The style list, in page order.
pub const STYLES: [(&str, TaskbarLookKind); 5] = [
    ("Windows default", TaskbarLookKind::Default),
    ("Opaque", TaskbarLookKind::Opaque),
    ("Clear", TaskbarLookKind::Clear),
    ("Blur", TaskbarLookKind::Blur),
    ("Acrylic", TaskbarLookKind::Acrylic),
];

/// The colour swatches (0xRRGGBB), in page order. The accent swatch and [`CUSTOM_COLOR`] follow them.
pub const PALETTE: [(&str, u32); 7] = [
    ("Black", 0x00_0000),
    ("Graphite", 0x20_2020),
    ("White", 0xFF_FFFF),
    ("Blue", 0x00_67C0),
    ("Violet", 0x6B_4FBB),
    ("Rose", 0xC4_2B5C),
    ("Green", 0x10_7C41),
];

pub const ACCENT_COLOR: &str = "Windows accent color";
pub const CUSTOM_COLOR: &str = "Custom";
pub const STYLE_LABEL: &str = "Style";
pub const COLOR_LABEL: &str = "Color";
pub const OPACITY_LABEL: &str = "Opacity";
pub const LINE_LABEL: &str = "Line above the taskbar";
/// A row's summary while its look is off: what the taskbar shows, not a look it doesn't.
pub const STATE_OFF: &str = "Off: the Desktop look is used";
pub const NEEDS_WINDOWS_11: &str = "Needs Windows 11.";

pub const SCROLL_VOLUME_TITLE: &str = "Scroll over the taskbar to change volume";
pub const SCROLL_VOLUME_DESCRIPTION: &str = "Turn the mouse wheel over the taskbar to raise or lower the volume.";

pub const AUTO_HIDE_TITLE: &str = "Automatically hide the taskbar";
pub const AUTO_HIDE_DESCRIPTION: &str = "The taskbar slides out of sight until you point at the edge of the screen.";
pub const AUTO_HIDE_UNAVAILABLE: &str = "The taskbar isn't running right now, so this can't be changed.";
pub const AUTO_HIDE_FAILED: &str = "Windows did not change the taskbar's auto-hide. Try again, or use Windows Settings.";

pub fn state_info(state: TaskbarState) -> &'static StateInfo {
    // In the order of TaskbarState::ALL, which a test checks.
    &STATES[state as usize]
}

pub fn style_name(kind: TaskbarLookKind) -> &'static str {
    STYLES.iter().find(|(_, style)| *style == kind).map_or("Windows default", |(name, _)| name)
}

/// A short description of a look, such as "Acrylic, 60%".
pub fn summary(look: TaskbarStateLook) -> String {
    let mut text = style_name(look.kind).to_owned();
    if look.use_accent && look.kind.has_color() {
        text.push_str(", accent color");
    }
    if look.kind.has_opacity() {
        text.push_str(&format!(", {}%", opacity(look.color)));
    }
    if !look.line {
        text.push_str(", no line");
    }
    text
}

/// What a state's row says under its title.
pub fn row_summary(state: TaskbarState, look: TaskbarStateLook) -> String {
    if state != TaskbarState::Desktop && !look.enabled { STATE_OFF.to_owned() } else { summary(look) }
}

/// The opacity in percent of a 0xAARRGGBB colour.
pub fn opacity(color: u32) -> u32 {
    (f64::from(color >> 24) * 100.0 / 255.0).round_ties_even() as u32
}

/// Changes to a look made on the page. Each also turns the look on: a change that never shows on the taskbar reads as a
/// control that doesn't work.
pub mod edit {
    use super::{TaskbarLookKind, TaskbarStateLook};

    fn on(look: TaskbarStateLook) -> TaskbarStateLook {
        TaskbarStateLook { enabled: true, ..look }
    }

    pub fn style(look: TaskbarStateLook, kind: TaskbarLookKind) -> TaskbarStateLook {
        // Acrylic without any tint looks like Blur; start it at a visible tint.
        let bare = kind == TaskbarLookKind::Acrylic && look.color >> 24 == 0;
        on(TaskbarStateLook { kind, color: if bare { 0x6600_0000 | look.color } else { look.color }, ..look })
    }

    /// `rgb` is 0xRRGGBB; the opacity stays.
    pub fn color(look: TaskbarStateLook, rgb: u32) -> TaskbarStateLook {
        on(TaskbarStateLook { color: (look.color & 0xFF00_0000) | (rgb & 0xFF_FFFF), use_accent: false, ..look })
    }

    pub fn accent(look: TaskbarStateLook) -> TaskbarStateLook {
        on(TaskbarStateLook { use_accent: true, ..look })
    }

    /// `percent` from 0 to 100. Save it once the slider settles, not on every step of a drag.
    pub fn opacity(look: TaskbarStateLook, percent: u32) -> TaskbarStateLook {
        let alpha = (f64::from(percent.min(100)) * 255.0 / 100.0).round_ties_even() as u32;
        on(TaskbarStateLook { color: (alpha << 24) | (look.color & 0xFF_FFFF), ..look })
    }

    pub fn line(look: TaskbarStateLook, line: bool) -> TaskbarStateLook {
        on(TaskbarStateLook { line, ..look })
    }
}

/// One style rule for the helper: every element of `type_name` and/or named `name`, inside an element of type `under`
/// when given, gets `property` ("Owner.Property") set to `value` (XAML text). The helper keeps the previous value and
/// puts it back when the rule goes away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StyleRule {
    pub under: &'static str,
    pub type_name: &'static str,
    pub name: &'static str,
    pub property: &'static str,
    pub value: &'static str,
}

impl StyleRule {
    pub const fn new(
        under: &'static str,
        type_name: &'static str,
        name: &'static str,
        property: &'static str,
        value: &'static str,
    ) -> Self {
        Self { under, type_name, name, property, value }
    }

    /// The rule as the helper reads it, or `None` when it could not be read back: '|' separates the fields, and a rule
    /// needs a type or a name.
    pub fn encode(&self) -> Option<String> {
        let fields = [self.under, self.type_name, self.name, self.property, self.value];
        let clean = fields.iter().all(|field| !field.contains(['|', '\0']));
        (clean && !(self.type_name.is_empty() && self.name.is_empty())).then(|| fields.join("|"))
    }
}

/// One choice of a taskbar detail and the rules it needs (none for Windows' own look).
#[derive(Debug, PartialEq)]
pub struct TweakOption {
    pub key: &'static str,
    pub label: &'static str,
    pub rules: &'static [StyleRule],
}

/// A taskbar detail with its choices; the first choice is Windows' own look.
#[derive(Debug, PartialEq)]
pub struct Tweak {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub options: &'static [TweakOption],
    /// Shown as a switch (on for the first choice) instead of a list.
    pub switch: bool,
}

const TEXT_BLOCK: &str = "Windows.UI.Xaml.Controls.TextBlock";
const IMAGE: &str = "Windows.UI.Xaml.Controls.Image";
const BORDER: &str = "Windows.UI.Xaml.Controls.Border";
const APP_BUTTON: &str = "Taskbar.TaskListButton";
const START_BUTTON: &str = "Taskbar.ExperienceToggleButton";
const CLOCK: &str = "SystemTray.DateTimeIconContent";
const VISIBILITY: &str = "UIElement.Visibility";
const COLLAPSED: &str = "Collapsed";
const WIDTH: &str = "FrameworkElement.Width";
const HEIGHT: &str = "FrameworkElement.Height";
const CORNERS: &str = "Border.CornerRadius";

const fn windows(label: &'static str) -> TweakOption {
    TweakOption { key: "default", label, rules: &[] }
}

/// The taskbar details. Element types and names come from the Windows 11 taskbar's own XAML (mapped on build 26300).
/// Every rule is anchored to the taskbar part it belongs to, so it cannot touch anything else in Explorer, and a choice
/// the running Windows does not have simply matches nothing.
pub const TWEAKS: &[Tweak] = &[
    Tweak {
        id: "indicator",
        title: "Running app indicator",
        description: "The short line under the buttons of apps that are open.",
        options: &[
            windows("Show"),
            TweakOption {
                key: "hidden",
                label: "Hide",
                rules: &[StyleRule::new(APP_BUTTON, "Windows.UI.Xaml.Shapes.Rectangle", "RunningIndicator", VISIBILITY, COLLAPSED)],
            },
        ],
        switch: true,
    },
    Tweak {
        id: "clock",
        title: "Clock",
        description: "What the clock in the corner of the taskbar shows.",
        options: &[
            windows("Time and date"),
            TweakOption {
                key: "time",
                label: "Time only",
                rules: &[StyleRule::new(CLOCK, TEXT_BLOCK, "DateInnerTextBlock", VISIBILITY, COLLAPSED)],
            },
            TweakOption {
                key: "date",
                label: "Date only",
                rules: &[StyleRule::new(CLOCK, TEXT_BLOCK, "TimeInnerTextBlock", VISIBILITY, COLLAPSED)],
            },
            TweakOption { key: "hidden", label: "Hidden", rules: &[StyleRule::new("", CLOCK, "", VISIBILITY, COLLAPSED)] },
        ],
        switch: false,
    },
    Tweak {
        id: "iconsize",
        title: "App icon size",
        description: "The size of app icons on the taskbar.",
        options: &[
            windows("Default"),
            TweakOption {
                key: "small",
                label: "Small",
                rules: &[StyleRule::new(APP_BUTTON, IMAGE, "Icon", WIDTH, "20"), StyleRule::new(APP_BUTTON, IMAGE, "Icon", HEIGHT, "20")],
            },
            TweakOption {
                key: "large",
                label: "Large",
                rules: &[StyleRule::new(APP_BUTTON, IMAGE, "Icon", WIDTH, "28"), StyleRule::new(APP_BUTTON, IMAGE, "Icon", HEIGHT, "28")],
            },
        ],
        switch: false,
    },
    Tweak {
        id: "corners",
        title: "Button corners",
        description: "Rounded or square corners on taskbar buttons.",
        options: &[
            windows("Rounded"),
            TweakOption {
                key: "square",
                label: "Square",
                rules: &[
                    StyleRule::new(APP_BUTTON, BORDER, "BackgroundElement", CORNERS, "0"),
                    StyleRule::new(START_BUTTON, BORDER, "BackgroundElement", CORNERS, "0"),
                ],
            },
        ],
        switch: false,
    },
];

pub fn tweak(id: &str) -> Option<&'static Tweak> {
    TWEAKS.iter().find(|tweak| tweak.id == id)
}

/// The rules for the saved choices; unknown ids and keys are ignored.
pub fn rules_for(choices: &BTreeMap<String, String>) -> Vec<StyleRule> {
    TWEAKS
        .iter()
        .filter_map(|tweak| tweak.options.iter().find(|option| choices.get(tweak.id).is_some_and(|key| key == option.key)))
        .flat_map(|option| option.rules.iter().copied())
        .collect()
}

/// Index of the saved choice for a detail (0, Windows' own look, when unset or unknown).
pub fn choice_index(tweak: &Tweak, choices: &BTreeMap<String, String>) -> usize {
    choices.get(tweak.id).and_then(|key| tweak.options.iter().position(|option| option.key == key)).unwrap_or(0)
}

/// Something search can find on the Taskbar page. The anchors are the ones [`crate`] uses for its rows: "look",
/// "look.<state>", "tweak.<id>", "scrollvolume" and "autohide".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchItem {
    pub title: &'static str,
    pub anchor: String,
    pub synonyms: Vec<&'static str>,
}

/// The search anchor of a state's row.
pub fn state_anchor(state: TaskbarState) -> String {
    format!("look.{}", state.name())
}

pub fn search_items() -> Vec<SearchItem> {
    let item = |title, anchor: String, first: &[&'static str], rest: &mut dyn Iterator<Item = &'static str>| SearchItem {
        title,
        anchor,
        synonyms: first.iter().copied().chain(rest).collect(),
    };
    let none = &mut std::iter::empty();
    let mut items = vec![item(
        "Taskbar look",
        "look".into(),
        &[
            "Taskbar",
            "transparent",
            "translucent",
            "TranslucentTB",
            "clear",
            "acrylic",
            "blur",
            "opaque",
            "solid",
            "color",
            "colour",
            "accent",
            "opacity",
            "tint",
            "maximized",
            "line",
            "states",
        ],
        none,
    )];
    items.extend(STATES.iter().map(|info| {
        item(info.search_title, state_anchor(info.state), &["Taskbar", "TranslucentTB", "look"], &mut info.synonyms.iter().copied())
    }));
    items.extend(
        TWEAKS
            .iter()
            .map(|t| item(t.title, format!("tweak.{}", t.id), &["Taskbar", "Windhawk"], &mut t.options.iter().map(|option| option.label))),
    );
    items.push(item(SCROLL_VOLUME_TITLE, "scrollvolume".into(), &["Taskbar", "Windhawk", "volume", "mouse wheel", "sound"], none));
    items.push(item(
        AUTO_HIDE_TITLE,
        "autohide".into(),
        &["Taskbar", "auto-hide", "autohide", "hide the taskbar", "taskbar behaviors"],
        none,
    ));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TaskbarSettings;

    #[test]
    fn the_details_are_anchored_to_the_taskbar() {
        for tweak in TWEAKS {
            assert!(tweak.options.len() >= 2 && tweak.options[0].key == "default" && tweak.options[0].rules.is_empty(), "{}", tweak.id);
            assert!(!tweak.switch || tweak.options.len() == 2);
            for (index, option) in tweak.options.iter().enumerate() {
                assert!(tweak.options[..index].iter().all(|other| other.key != option.key), "{}: {} repeats", tweak.id, option.key);
                assert!(index == 0 || !option.rules.is_empty());
                for rule in option.rules {
                    assert!(rule.encode().is_some());
                    // Nothing else in Explorer may match.
                    let own = |text: &str| text.starts_with("Taskbar.") || text.starts_with("SystemTray.");
                    assert!(own(rule.under) || own(rule.type_name), "{}: {rule:?} is not anchored", tweak.id);
                }
            }
        }
        assert_eq!(StyleRule::new("", "A|B", "", "UIElement.Opacity", "1").encode(), None);
        assert_eq!(StyleRule::new("A", "", "", "UIElement.Opacity", "1").encode(), None);
        assert_eq!(StyleRule::new("A", "B", "", "C.D", "1").encode().as_deref(), Some("A|B||C.D|1"));
    }

    #[test]
    fn only_known_choices_are_kept() {
        let mut settings = TaskbarSettings::default();
        for (id, key) in [("clock", "time"), ("nope", "x"), ("corners", "default"), ("iconsize", "huge")] {
            settings.tweaks.insert(id.into(), key.into());
        }
        let saved = settings.normalized();
        assert_eq!(saved.tweaks.len(), 1);
        let rules = rules_for(&saved.tweaks);
        assert!(matches!(rules[..], [StyleRule { name: "DateInnerTextBlock", value: "Collapsed", .. }]));
        let clock = tweak("clock").unwrap();
        assert_eq!(choice_index(clock, &saved.tweaks), 1);
        assert_eq!(choice_index(tweak("corners").unwrap(), &saved.tweaks), 0);
        assert!(saved.with_tweak(clock, 0).tweaks.is_empty());
    }

    #[test]
    fn rows_and_summaries() {
        for (info, state) in STATES.iter().zip(TaskbarState::ALL) {
            assert_eq!(info.state, state);
            assert_eq!(info.switch_name.is_none(), state == TaskbarState::Desktop);
        }
        let look = TaskbarStateLook { enabled: true, kind: TaskbarLookKind::Acrylic, color: 0x9920_2020, line: true, use_accent: false };
        assert_eq!(summary(look), "Acrylic, 60%");
        assert_eq!(summary(TaskbarStateLook { use_accent: true, line: false, ..look }), "Acrylic, accent color, 60%, no line");
        assert_eq!(summary(TaskbarStateLook { kind: TaskbarLookKind::Opaque, use_accent: true, ..look }), "Opaque, accent color");
        assert_eq!(summary(TaskbarStateLook { kind: TaskbarLookKind::Blur, use_accent: true, ..look }), "Blur");
        assert_eq!(summary(TaskbarStateLook { kind: TaskbarLookKind::Default, use_accent: true, ..look }), "Windows default");
        assert_eq!(row_summary(TaskbarState::StartOpen, TaskbarStateLook { enabled: false, ..look }), STATE_OFF);
    }

    #[test]
    fn edits_turn_the_look_on() {
        let off = TaskbarStateLook::default_for(TaskbarState::VisibleWindow);
        for changed in [
            edit::style(off, TaskbarLookKind::Blur),
            edit::color(off, 0x12_3456),
            edit::accent(off),
            edit::opacity(off, 40),
            edit::line(off, false),
        ] {
            assert!(changed.enabled);
        }
        let clear = TaskbarStateLook { color: 0x00AA_BBCC, ..off };
        assert_eq!(edit::style(clear, TaskbarLookKind::Acrylic).color, 0x66AA_BBCC);
        assert_eq!(edit::style(clear, TaskbarLookKind::Opaque).color, 0x00AA_BBCC);
        assert_eq!(edit::color(TaskbarStateLook { use_accent: true, ..off }, 0xFF12_3456).color, 0x3312_3456);
        for percent in (0..=100).step_by(5) {
            assert_eq!(opacity(edit::opacity(off, percent).color), percent);
        }
    }

    #[test]
    fn search_finds_every_row() {
        let items = search_items();
        assert_eq!(items.len(), 1 + STATES.len() + TWEAKS.len() + 2);
        assert!(items.iter().any(|i| i.anchor == "look.TaskViewOpen" && i.synonyms.contains(&"win+tab")));
        assert!(items.iter().any(|i| i.anchor == "tweak.clock" && i.synonyms.contains(&"Date only")));
    }
}

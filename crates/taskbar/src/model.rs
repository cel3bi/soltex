//! The taskbar settings and their JSON, as kept in the app's settings file.

use std::collections::BTreeMap;
use std::ops::Index;

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::catalog;

/// How the taskbar background is drawn. The numbers are shared with the helper inside Explorer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub enum TaskbarLookKind {
    #[default]
    Default = 0,
    Clear = 1,
    Opaque = 2,
    Acrylic = 3,
    Blur = 4,
}

impl TaskbarLookKind {
    pub const ALL: [Self; 5] = [Self::Default, Self::Clear, Self::Opaque, Self::Acrylic, Self::Blur];

    fn name(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Clear => "Clear",
            Self::Opaque => "Opaque",
            Self::Acrylic => "Acrylic",
            Self::Blur => "Blur",
        }
    }

    /// A name in any case, or a number; a number without a meaning is Windows' own look. `None` for a name nobody knows.
    fn read(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => number.as_i64().map(|n| Self::ALL.into_iter().find(|kind| *kind as i64 == n).unwrap_or_default()),
            Value::String(text) => Self::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(text.trim())),
            _ => None,
        }
    }

    /// Whether the look has a colour of its own: Windows' look and Blur have none.
    pub fn has_color(self) -> bool {
        matches!(self, Self::Clear | Self::Opaque | Self::Acrylic)
    }

    /// Whether the colour's opacity shows: Opaque ignores it.
    pub fn has_opacity(self) -> bool {
        matches!(self, Self::Clear | Self::Acrylic)
    }
}

/// What is going on around a taskbar. Each state can have its own look; when several apply, the first enabled one in
/// [`crate::states::PRECEDENCE`] wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub enum TaskbarState {
    Desktop,
    VisibleWindow,
    MaximizedWindow,
    StartOpen,
    SearchOpen,
    TaskViewOpen,
    BatterySaver,
}

impl TaskbarState {
    pub const ALL: [Self; 7] = [
        Self::Desktop,
        Self::VisibleWindow,
        Self::MaximizedWindow,
        Self::StartOpen,
        Self::SearchOpen,
        Self::TaskViewOpen,
        Self::BatterySaver,
    ];

    /// The name used in the settings file and in search anchors.
    pub fn name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::VisibleWindow => "VisibleWindow",
            Self::MaximizedWindow => "MaximizedWindow",
            Self::StartOpen => "StartOpen",
            Self::SearchOpen => "SearchOpen",
            Self::TaskViewOpen => "TaskViewOpen",
            Self::BatterySaver => "BatterySaver",
        }
    }
}

/// The taskbar's look in one state. `color` is 0xAARRGGBB; its alpha is the opacity of the tint (Clear, Acrylic) and is
/// ignored by Opaque. With `use_accent` the colour follows Windows' accent colour and only the alpha of `color` is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct TaskbarStateLook {
    pub enabled: bool,
    pub kind: TaskbarLookKind,
    pub color: u32,
    pub line: bool,
    pub use_accent: bool,
}

impl TaskbarStateLook {
    /// The look a state starts with: Desktop as Windows draws it, the others off with a look that suits them.
    pub const fn default_for(state: TaskbarState) -> Self {
        let (enabled, kind, color) = match state {
            TaskbarState::Desktop => (true, TaskbarLookKind::Default, 0),
            TaskbarState::VisibleWindow => (false, TaskbarLookKind::Clear, 0x3300_0000),
            TaskbarState::MaximizedWindow | TaskbarState::BatterySaver => (false, TaskbarLookKind::Opaque, 0xFF20_2020),
            TaskbarState::StartOpen | TaskbarState::SearchOpen | TaskbarState::TaskViewOpen => {
                (false, TaskbarLookKind::Acrylic, 0x6620_2020)
            }
        };
        Self { enabled, kind, color, line: true, use_accent: false }
    }

    /// `None` for anything this version cannot read, such as a style added by a newer one. A missing field counts as
    /// off or zero, as the file format has always had it.
    fn read(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        let flag = |name: &str| fields.get(name).map_or(Some(false), Value::as_bool);
        Some(Self {
            enabled: flag("Enabled")?,
            kind: fields.get("Kind").map_or(Some(TaskbarLookKind::Default), TaskbarLookKind::read)?,
            color: fields.get("Color").map_or(Some(0), read_color)?,
            line: flag("Line")?,
            use_accent: flag("UseAccent")?,
        })
    }

    /// True for exactly what Windows draws itself.
    pub fn is_windows_default(&self) -> bool {
        self.kind == TaskbarLookKind::Default && self.line
    }
}

fn read_color(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// A look for every state. Desktop is always enabled once the settings are normalized.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TaskbarStates([TaskbarStateLook; TaskbarState::ALL.len()]);

impl Default for TaskbarStates {
    fn default() -> Self {
        Self(TaskbarState::ALL.map(TaskbarStateLook::default_for))
    }
}

impl TaskbarStates {
    pub fn get(&self, state: TaskbarState) -> TaskbarStateLook {
        self.0[state as usize]
    }

    pub fn set(&mut self, state: TaskbarState, look: TaskbarStateLook) {
        self.0[state as usize] = look;
    }

    pub fn iter(&self) -> impl Iterator<Item = (TaskbarState, TaskbarStateLook)> + '_ {
        TaskbarState::ALL.into_iter().map(|state| (state, self.get(state)))
    }

    /// Whether the state's look is in use. Desktop always is.
    pub fn enabled(&self, state: TaskbarState) -> bool {
        state == TaskbarState::Desktop || self.get(state).enabled
    }

    /// A state name nobody knows, or a look that cannot be read, skips only that state: it keeps its starting look.
    fn read(value: &Value) -> Self {
        let mut states = Self::default();
        for (name, look) in value.as_object().into_iter().flatten() {
            let known = TaskbarState::ALL.into_iter().find(|state| state.name().eq_ignore_ascii_case(name));
            if let (Some(state), Some(look)) = (known, TaskbarStateLook::read(look)) {
                states.set(state, look);
            }
        }
        states
    }
}

impl Index<TaskbarState> for TaskbarStates {
    type Output = TaskbarStateLook;
    fn index(&self, state: TaskbarState) -> &TaskbarStateLook {
        &self.0[state as usize]
    }
}

impl Serialize for TaskbarStates {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(TaskbarState::ALL.len()))?;
        for (state, look) in self.iter() {
            map.serialize_entry(state.name(), &look)?;
        }
        map.end()
    }
}

/// The taskbar's part of the app settings. Put it in the app's settings struct with `#[serde(flatten)]`: its JSON names
/// (`TaskbarStates`, `TaskbarTweaks`, `TaskbarScrollVolume`) sit next to the app's own.
///
/// Reading never fails on a value it cannot use, and always gives normalized settings. A file from version 1.0, which
/// kept one look, its colour and line and an optional look while a window was maximized, is converted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TaskbarSettings {
    #[serde(rename = "TaskbarStates")]
    pub states: TaskbarStates,
    /// Detail id to choice key (see [`catalog::TWEAKS`]). A detail that isn't listed keeps Windows' look.
    #[serde(rename = "TaskbarTweaks")]
    pub tweaks: BTreeMap<String, String>,
    /// Scrolling over the taskbar changes the volume.
    #[serde(rename = "TaskbarScrollVolume")]
    pub scroll_volume: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Saved {
    #[serde(rename = "TaskbarStates")]
    states: Option<Value>,
    #[serde(rename = "TaskbarTweaks")]
    tweaks: Option<Value>,
    #[serde(rename = "TaskbarScrollVolume")]
    scroll_volume: Option<Value>,
    // Version 1.0 only; never written again.
    #[serde(rename = "TaskbarLook")]
    look: Option<Value>,
    #[serde(rename = "TaskbarColor")]
    color: Option<Value>,
    #[serde(rename = "TaskbarLine")]
    line: Option<Value>,
    #[serde(rename = "TaskbarMaximizedLook")]
    maximized_look: Option<Value>,
}

impl<'de> Deserialize<'de> for TaskbarSettings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let saved = Saved::deserialize(deserializer)?;
        let mut settings = Self {
            states: saved.states.as_ref().map(TaskbarStates::read).unwrap_or_default(),
            tweaks: saved
                .tweaks
                .as_ref()
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(id, key)| Some((id.clone(), key.as_str()?.to_owned())))
                .collect(),
            scroll_volume: saved.scroll_volume.as_ref().and_then(Value::as_bool).unwrap_or(false),
        };
        settings.take_version_one(&saved);
        Ok(settings.normalized())
    }
}

impl TaskbarSettings {
    /// The 1.0 look becomes the Desktop look. Its maximized look, when it made a difference (only over a chosen look, and
    /// only when it differed from it), becomes the enabled Window maximized look with the same colour and line; one that
    /// had no effect stays saved there, switched off.
    fn take_version_one(&mut self, saved: &Saved) {
        if [&saved.look, &saved.color, &saved.line, &saved.maximized_look].into_iter().all(Option::is_none) {
            return;
        }
        let kind = saved.look.as_ref().and_then(TaskbarLookKind::read).unwrap_or_default();
        let color = saved.color.as_ref().and_then(read_color).unwrap_or(0);
        let line = saved.line.as_ref().and_then(Value::as_bool).unwrap_or(true);
        self.states.set(TaskbarState::Desktop, TaskbarStateLook { enabled: true, kind, color, line, use_accent: false });
        // A number without a meaning was no maximized look at all.
        let known = |value: &&Value| value.as_i64().is_none_or(|n| (0..=4).contains(&n));
        if let Some(maximized) = saved.maximized_look.as_ref().filter(known).and_then(TaskbarLookKind::read) {
            let enabled = kind != TaskbarLookKind::Default && maximized != kind;
            // Version 1.0 drew its "Windows default" maximized look exactly as Windows does, line included.
            let line = maximized == TaskbarLookKind::Default || line;
            self.states.set(TaskbarState::MaximizedWindow, TaskbarStateLook { enabled, kind: maximized, color, line, use_accent: false });
        }
    }

    /// Desktop on, and only details and choices this version has; a choice that is Windows' own is not kept.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.states.0[TaskbarState::Desktop as usize].enabled = true;
        self.tweaks.retain(|id, key| catalog::tweak(id).is_some_and(|tweak| tweak.options.iter().skip(1).any(|option| option.key == key)));
        self
    }

    pub fn look(&self, state: TaskbarState) -> TaskbarStateLook {
        self.states.get(state)
    }

    /// These settings with one state's look changed.
    #[must_use]
    pub fn with_state(mut self, state: TaskbarState, change: impl FnOnce(TaskbarStateLook) -> TaskbarStateLook) -> Self {
        self.states.set(state, change(self.look(state)));
        self.normalized()
    }

    /// These settings with a detail set to its choice at `index` (0 is Windows' own look).
    #[must_use]
    pub fn with_tweak(mut self, tweak: &catalog::Tweak, index: usize) -> Self {
        self.tweaks.remove(tweak.id);
        if let Some(option) = tweak.options.get(index).filter(|_| index > 0) {
            self.tweaks.insert(tweak.id.to_owned(), option.key.to_owned());
        }
        self
    }

    /// True when anything differs from Windows' own taskbar: a look in an enabled state, or a detail.
    pub fn configured(&self) -> bool {
        self.states.iter().any(|(state, look)| self.states.enabled(state) && !look.is_windows_default())
            || !catalog::rules_for(&self.tweaks).is_empty()
    }

    /// True when the details are the only thing in use, so a problem with the helper belongs next to them rather than
    /// next to the look.
    pub fn only_details(&self) -> bool {
        self.look(TaskbarState::Desktop).is_windows_default()
            && self.states.iter().all(|(state, look)| state == TaskbarState::Desktop || !look.enabled)
            && !self.tweaks.is_empty()
    }

    pub fn uses_accent(&self) -> bool {
        self.states.iter().any(|(state, look)| self.states.enabled(state) && look.use_accent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(json: &str) -> TaskbarSettings {
        serde_json::from_str(json).unwrap()
    }

    fn look(enabled: bool, kind: TaskbarLookKind, color: u32, line: bool) -> TaskbarStateLook {
        TaskbarStateLook { enabled, kind, color, line, use_accent: false }
    }

    #[test]
    fn a_version_one_look_is_kept() {
        let s = load(
            r#"{ "SchemaVersion": 1, "Theme": "Dark", "TaskbarLook": "Clear", "TaskbarColor": 1073768384, "TaskbarLine": false,
                 "TaskbarMaximizedLook": "Opaque", "TaskbarTweaks": { "clock": "time" }, "TaskbarScrollVolume": true, "DesktopGroups": [] }"#,
        );
        assert_eq!(s.look(TaskbarState::Desktop), look(true, TaskbarLookKind::Clear, 0x4000_67C0, false));
        assert_eq!(s.look(TaskbarState::MaximizedWindow), look(true, TaskbarLookKind::Opaque, 0x4000_67C0, false));
        for state in TaskbarState::ALL {
            if !matches!(state, TaskbarState::Desktop | TaskbarState::MaximizedWindow) {
                assert_eq!(s.look(state), TaskbarStateLook::default_for(state));
            }
        }
        assert_eq!(s.tweaks["clock"], "time");
        assert!(s.scroll_volume);

        let saved = serde_json::to_string(&s).unwrap();
        for gone in ["\"TaskbarLook\"", "\"TaskbarColor\"", "\"TaskbarLine\"", "TaskbarMaximizedLook"] {
            assert!(!saved.contains(gone), "{gone} must not be written: {saved}");
        }
        assert_eq!(load(&saved), s);

        // Over Windows' own background the 1.0 maximized look did nothing: it stays saved, switched off.
        let s = load(r#"{ "TaskbarLook": "Default", "TaskbarColor": 0, "TaskbarLine": true, "TaskbarMaximizedLook": "Acrylic" }"#);
        assert_eq!(s.look(TaskbarState::Desktop), TaskbarStateLook::default_for(TaskbarState::Desktop));
        assert_eq!(s.look(TaskbarState::MaximizedWindow), look(false, TaskbarLookKind::Acrylic, 0, true));
        assert!(!s.configured());

        // A "Windows default" maximized look drew Windows' own taskbar, line included.
        let s =
            load(r#"{ "TaskbarLook": "Acrylic", "TaskbarColor": 1711276032, "TaskbarLine": false, "TaskbarMaximizedLook": "Default" }"#);
        assert_eq!(s.look(TaskbarState::MaximizedWindow), look(true, TaskbarLookKind::Default, 0x6600_0000, true));

        let s = load(r#"{ "TaskbarLook": 9, "TaskbarMaximizedLook": null }"#);
        assert_eq!(s, TaskbarSettings::default());
        // A maximized look number without a meaning leaves that state alone.
        let s = load(r#"{ "TaskbarLook": 1, "TaskbarMaximizedLook": 9 }"#);
        assert_eq!(s.look(TaskbarState::MaximizedWindow), TaskbarStateLook::default_for(TaskbarState::MaximizedWindow));
    }

    #[test]
    fn unknown_names_and_values_skip_only_themselves() {
        let s = load(
            r#"{ "TaskbarStates": {
                "Desktop": { "Enabled": false, "Kind": "Acrylic", "Color": 1711276032, "Line": true, "UseAccent": true },
                "Fullscreen": { "Enabled": true, "Kind": "Clear", "Color": 0, "Line": true },
                "startopen": { "Enabled": true, "Kind": "blur", "Color": 0, "Line": false, "Later": [1] } } }"#,
        );
        assert_eq!(
            s.look(TaskbarState::Desktop),
            TaskbarStateLook { use_accent: true, ..look(true, TaskbarLookKind::Acrylic, 0x6600_0000, true) }
        );
        assert_eq!(s.look(TaskbarState::StartOpen), look(true, TaskbarLookKind::Blur, 0, false));

        let s = load(
            r#"{ "TaskbarScrollVolume": true, "TaskbarTweaks": { "clock": "time", "corners": 4 }, "TaskbarStates": {
                "Desktop": { "Enabled": true, "Kind": "Frosted", "Color": 1711276032, "Line": true },
                "SearchOpen": 7, "TaskViewOpen": null,
                "BatterySaver": { "Enabled": true, "Kind": "Clear", "Color": 4294967296, "Line": true },
                "StartOpen": { "Enabled": true, "Kind": 4, "Color": 0, "Line": false } } }"#,
        );
        assert!(s.scroll_volume);
        assert_eq!(s.tweaks.len(), 1);
        for state in [TaskbarState::Desktop, TaskbarState::SearchOpen, TaskbarState::TaskViewOpen, TaskbarState::BatterySaver] {
            assert_eq!(s.look(state), TaskbarStateLook::default_for(state));
        }
        assert_eq!(s.look(TaskbarState::StartOpen), look(true, TaskbarLookKind::Blur, 0, false));

        for broken in
            [r#"{ "TaskbarStates": [1, 2] }"#, r#"{ "TaskbarStates": null, "TaskbarTweaks": 3, "TaskbarScrollVolume": "yes" }"#, "{}"]
        {
            assert_eq!(load(broken), TaskbarSettings::default());
        }
    }

    #[test]
    fn written_as_the_older_version_reads_it() {
        let s = TaskbarSettings::default().with_state(TaskbarState::Desktop, |l| TaskbarStateLook {
            kind: TaskbarLookKind::Acrylic,
            color: 0x9900_0000,
            use_accent: true,
            ..l
        });
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.starts_with(
            r#"{"TaskbarStates":{"Desktop":{"Enabled":true,"Kind":"Acrylic","Color":2566914048,"Line":true,"UseAccent":true},"VisibleWindow":{"Enabled":false,"Kind":"Clear","Color":855638016,"Line":true,"UseAccent":false},"MaximizedWindow":"#
        ));
        assert!(json.ends_with(r#""TaskbarTweaks":{},"TaskbarScrollVolume":false}"#), "{json}");
    }

    #[test]
    fn sits_flat_inside_the_app_settings() {
        #[derive(Serialize, Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct App {
            theme: String,
            #[serde(flatten)]
            taskbar: TaskbarSettings,
        }
        let app: App = serde_json::from_str(
            r#"{ "Theme": "Dark", "Other": {}, "TaskbarLook": "Clear", "TaskbarTweaks": { "clock": "date" }, "TaskbarStates": 5 }"#,
        )
        .unwrap();
        assert_eq!(app.theme, "Dark");
        assert_eq!(app.taskbar.look(TaskbarState::Desktop), look(true, TaskbarLookKind::Clear, 0, true));
        let again: App = serde_json::from_str(&serde_json::to_string(&app).unwrap()).unwrap();
        assert_eq!(again.taskbar, app.taskbar);
    }

    #[test]
    fn only_details_in_use() {
        let details = TaskbarSettings::default().with_tweak(catalog::tweak("clock").unwrap(), 1);
        assert!(details.only_details() && details.configured());
        let change = |state, f: fn(TaskbarStateLook) -> TaskbarStateLook| details.clone().with_state(state, f);
        assert!(!change(TaskbarState::Desktop, |l| TaskbarStateLook { kind: TaskbarLookKind::Clear, ..l }).only_details());
        assert!(!change(TaskbarState::Desktop, |l| TaskbarStateLook { line: false, ..l }).only_details());
        assert!(!change(TaskbarState::StartOpen, |l| TaskbarStateLook { enabled: true, ..l }).only_details());
        assert!(!TaskbarSettings::default().only_details());
        // Desktop can never be switched off.
        assert!(change(TaskbarState::Desktop, |l| TaskbarStateLook { enabled: false, ..l }).look(TaskbarState::Desktop).enabled);
    }
}

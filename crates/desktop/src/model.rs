//! The desktop settings and their JSON, as kept in the app's settings file.
//!
//! Each part is one key of that file and has a type of its own: [`DesktopGroups`], [`DesktopWidgets`],
//! [`DesktopArrange`] and [`LiveWallpaper`]. [`DesktopSettings`] is the four together. Reading never fails on a value it
//! cannot use and always gives normalized settings: a broken field falls back alone, a broken entry is skipped alone.

use std::collections::HashSet;
use std::ops::Deref;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Longest path kept for the wallpaper and the groups, in UTF-16 units; longer ones are dropped.
pub const MAXIMUM_PATH: usize = 1024;
/// Longest group title kept, in UTF-16 units.
pub const MAXIMUM_TITLE: usize = 100;
pub const MAXIMUM_GROUPS: usize = 24;
/// Most items a group keeps or shows.
pub const MAXIMUM_ITEMS: usize = 200;

pub const MINIMUM_WIDTH: f64 = 180.0;
pub const MINIMUM_HEIGHT: f64 = 120.0;
pub const MAXIMUM_SIZE: f64 = 2000.0;
pub const DEFAULT_WIDTH: f64 = 280.0;
pub const DEFAULT_HEIGHT: f64 = 220.0;
const DEFAULT_PLACE: f64 = 24.0;

/// A box on the desktop: a live view of `folder`, or the person's own list of `items` (files, folders or shortcuts
/// dropped on it). Its place and size are in device-independent pixels.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct DesktopGroup {
    pub id: String,
    pub title: String,
    pub folder: Option<String>,
    pub items: Vec<String>,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub rolled_up: bool,
    /// The scale (1.5 for 150%) of the display it was put on. The same `left` can lie on two displays with different
    /// scales; this tells them apart. Versions before 2.0 skip it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
}

impl DesktopGroup {
    fn read(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        let text = |name: &str| fields.get(name).and_then(Value::as_str);
        let size = |name: &str, start: f64, least: f64| number(fields, name).unwrap_or(start).clamp(least, MAXIMUM_SIZE);
        let mut seen = HashSet::new();
        Some(Self {
            id: text("Id").filter(|id| !id.trim().is_empty())?.to_owned(),
            title: clean_title(text("Title").unwrap_or_default()).unwrap_or_else(|| "Group".to_owned()),
            folder: text("Folder").and_then(clean_path),
            items: fields
                .get("Items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| clean_path(item.as_str()?))
                .filter(|path| seen.insert(path.to_lowercase()))
                .take(MAXIMUM_ITEMS)
                .collect(),
            left: number(fields, "Left").unwrap_or(DEFAULT_PLACE),
            top: number(fields, "Top").unwrap_or(DEFAULT_PLACE),
            width: size("Width", DEFAULT_WIDTH, MINIMUM_WIDTH),
            height: size("Height", DEFAULT_HEIGHT, MINIMUM_HEIGHT),
            rolled_up: fields.get("RolledUp").and_then(Value::as_bool).unwrap_or(false),
            scale: scale(fields),
        })
    }

    /// The line under the group's name on the Desktop page.
    pub fn detail(&self) -> String {
        match (&self.folder, self.items.len()) {
            (Some(folder), _) => folder.clone(),
            (None, 0) => "Empty. Drop files, folders or shortcuts on it.".to_owned(),
            (None, 1) => "1 item".to_owned(),
            (None, count) => format!("{count} items"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum DesktopWidgetKind {
    Clock,
    System,
    Network,
}

impl DesktopWidgetKind {
    pub const ALL: [Self; 3] = [Self::Clock, Self::System, Self::Network];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::System => "System",
            Self::Network => "Network",
        }
    }

    /// Its name on the Desktop page.
    pub fn title(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::System => "CPU and memory",
            Self::Network => "Network speed",
        }
    }

    fn read(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => Self::ALL.into_iter().find(|kind| Some(*kind as i64) == number.as_i64()),
            Value::String(text) => Self::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(text.trim())),
            _ => None,
        }
    }
}

/// A widget and where it sits, in device-independent pixels.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct DesktopWidget {
    pub kind: DesktopWidgetKind,
    pub left: f64,
    pub top: f64,
    /// As for [`DesktopGroup::scale`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
}

impl DesktopWidget {
    fn read(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        Some(Self {
            kind: fields.get("Kind").map_or(Some(DesktopWidgetKind::Clock), DesktopWidgetKind::read)?,
            left: number(fields, "Left").unwrap_or(DEFAULT_PLACE),
            top: number(fields, "Top").unwrap_or(DEFAULT_PLACE),
            scale: scale(fields),
        })
    }
}

/// `DesktopGroups` in the settings file, in the order they were added.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct DesktopGroups(pub Vec<DesktopGroup>);

impl DesktopGroups {
    fn read(value: &Value) -> Self {
        let mut ids = HashSet::new();
        let entries = value.as_array().into_iter().flatten().filter_map(DesktopGroup::read);
        Self(entries.filter(|group| ids.insert(group.id.clone())).take(MAXIMUM_GROUPS).collect())
    }

    pub fn get(&self, id: &str) -> Option<&DesktopGroup> {
        self.0.iter().find(|group| group.id == id)
    }
}

/// `DesktopWidgets` in the settings file: at most one of each kind.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct DesktopWidgets(pub Vec<DesktopWidget>);

impl DesktopWidgets {
    fn read(value: &Value) -> Self {
        let mut kinds = HashSet::new();
        let entries = value.as_array().into_iter().flatten().filter_map(DesktopWidget::read);
        Self(entries.filter(|widget| kinds.insert(widget.kind)).collect())
    }

    pub fn shows(&self, kind: DesktopWidgetKind) -> bool {
        self.0.iter().any(|widget| widget.kind == kind)
    }
}

/// `DesktopArrange` in the settings file: groups and widgets can be moved and resized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct DesktopArrange(pub bool);

impl DesktopArrange {
    fn read(value: &Value) -> Self {
        Self(value.as_bool().unwrap_or(false))
    }
}

/// `LiveWallpaper` in the settings file: the video shown as the desktop background, or nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct LiveWallpaper(pub Option<String>);

impl LiveWallpaper {
    fn read(value: &Value) -> Self {
        Self(value.as_str().and_then(clean_path))
    }
}

impl Deref for DesktopGroups {
    type Target = [DesktopGroup];
    fn deref(&self) -> &[DesktopGroup] {
        &self.0
    }
}

impl Deref for DesktopWidgets {
    type Target = [DesktopWidget];
    fn deref(&self) -> &[DesktopWidget] {
        &self.0
    }
}

macro_rules! read_leniently {
    ($($part:ty),*) => {$(
        impl<'de> Deserialize<'de> for $part {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Ok(Self::read(&Value::deserialize(deserializer)?))
            }
        }
    )*};
}
read_leniently!(DesktopGroups, DesktopWidgets, DesktopArrange, LiveWallpaper);

/// The desktop's part of the app settings. Read from the whole settings object, or put in a struct with
/// `#[serde(flatten)]`: its JSON names sit next to the app's own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopSettings {
    #[serde(rename = "DesktopGroups")]
    pub groups: DesktopGroups,
    #[serde(rename = "DesktopWidgets")]
    pub widgets: DesktopWidgets,
    #[serde(rename = "DesktopArrange")]
    pub arrange: DesktopArrange,
    #[serde(rename = "LiveWallpaper")]
    pub wallpaper: LiveWallpaper,
}

impl DesktopSettings {
    /// Whether a group or a widget is on the desktop.
    pub fn has_surfaces(&self) -> bool {
        !self.groups.is_empty() || !self.widgets.is_empty()
    }

    /// These settings with a group renamed. An empty name leaves it as it was.
    #[must_use]
    pub fn with_title(mut self, id: &str, title: &str) -> Self {
        if let (Some(group), Some(title)) = (self.group_mut(id), clean_title(title)) {
            group.title = title;
        }
        self
    }

    #[must_use]
    pub fn without_group(mut self, id: &str) -> Self {
        self.groups.0.retain(|group| group.id != id);
        self
    }

    #[must_use]
    pub fn without_widget(mut self, kind: DesktopWidgetKind) -> Self {
        self.widgets.0.retain(|widget| widget.kind != kind);
        self
    }

    #[must_use]
    pub fn with_arrange(mut self, on: bool) -> Self {
        self.arrange = DesktopArrange(on);
        self
    }

    /// These settings with another video, or none.
    #[must_use]
    pub fn with_wallpaper(mut self, video: Option<&str>) -> Self {
        self.wallpaper = LiveWallpaper(video.and_then(clean_path));
        self
    }

    fn group_mut(&mut self, id: &str) -> Option<&mut DesktopGroup> {
        self.groups.0.iter_mut().find(|group| group.id == id)
    }
}

/// Something the person did on the desktop itself.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Edit {
    /// Moved or resized. A rolled up group keeps the height it opens to.
    GroupPlaced {
        id: String,
        left: f64,
        top: f64,
        width: f64,
        height: f64,
        scale: f64,
    },
    GroupRolled {
        id: String,
        up: bool,
    },
    GroupRenamed {
        id: String,
        title: String,
    },
    ItemsAdded {
        id: String,
        paths: Vec<String>,
    },
    ItemRemoved {
        id: String,
        path: String,
    },
    WidgetPlaced {
        kind: DesktopWidgetKind,
        left: f64,
        top: f64,
        scale: f64,
    },
    Arrange(bool),
}

impl Edit {
    pub fn apply(self, settings: &mut DesktopSettings) {
        match self {
            Self::GroupPlaced { id, left, top, width, height, scale } => {
                if let Some(group) = settings.group_mut(&id) {
                    (group.left, group.top, group.scale) = (left, top, Some(scale));
                    group.width = width.clamp(MINIMUM_WIDTH, MAXIMUM_SIZE);
                    if !group.rolled_up {
                        group.height = height.clamp(MINIMUM_HEIGHT, MAXIMUM_SIZE);
                    }
                }
            }
            Self::GroupRolled { id, up } => {
                if let Some(group) = settings.group_mut(&id) {
                    group.rolled_up = up;
                }
            }
            Self::GroupRenamed { id, title } => *settings = std::mem::take(settings).with_title(&id, &title),
            Self::ItemsAdded { id, paths } => {
                if let Some(group) = settings.group_mut(&id).filter(|group| group.folder.is_none()) {
                    for path in paths.iter().filter_map(|path| clean_path(path)) {
                        if group.items.len() < MAXIMUM_ITEMS && !group.items.iter().any(|item| same_path(item, &path)) {
                            group.items.push(path);
                        }
                    }
                }
            }
            Self::ItemRemoved { id, path } => {
                if let Some(group) = settings.group_mut(&id) {
                    group.items.retain(|item| !same_path(item, &path));
                }
            }
            Self::WidgetPlaced { kind, left, top, scale } => {
                if let Some(widget) = settings.widgets.0.iter_mut().find(|widget| widget.kind == kind) {
                    (widget.left, widget.top, widget.scale) = (left, top, Some(scale));
                }
            }
            Self::Arrange(on) => settings.arrange = DesktopArrange(on),
        }
    }
}

/// Whether two paths name the same file as far as their text tells.
pub(crate) fn same_path(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// `None` for a title with nothing in it.
fn clean_title(title: &str) -> Option<String> {
    let title = title.trim();
    let mut units = 0;
    let kept = title.chars().take_while(|letter| {
        units += letter.len_utf16();
        units <= MAXIMUM_TITLE
    });
    Some(kept.collect::<String>()).filter(|title| !title.is_empty())
}

fn clean_path(path: &str) -> Option<String> {
    (!path.trim().is_empty() && path.encode_utf16().count() <= MAXIMUM_PATH).then(|| path.to_owned())
}

fn number(fields: &Map<String, Value>, name: &str) -> Option<f64> {
    fields.get(name).and_then(Value::as_f64).filter(|number| number.is_finite())
}

fn scale(fields: &Map<String, Value>) -> Option<f64> {
    number(fields, "Scale").filter(|scale| (0.5..=10.0).contains(scale))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn group(id: &str) -> DesktopGroup {
        DesktopGroup {
            id: id.to_owned(),
            title: "Work".to_owned(),
            folder: None,
            items: Vec::new(),
            left: 24.0,
            top: 24.0,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            rolled_up: false,
            scale: None,
        }
    }

    fn load(json: &str) -> DesktopSettings {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn groups_and_widgets_are_normalized() {
        let s = load(
            r#"{ "Theme": "Dark", "DesktopGroups": [
                { "Id": "a", "Title": "  Work  ", "Folder": null, "Items": ["C:\\x", "", "C:\\y", "c:\\X", 7], "Left": null, "Top": 10, "Width": 20, "Height": 5000, "RolledUp": false },
                { "Id": "a", "Title": "Duplicate", "Folder": null, "Items": [], "Left": 0, "Top": 0, "Width": 300, "Height": 300 },
                { "Id": "", "Title": "No id", "Items": [], "Left": 0, "Top": 0, "Width": 300, "Height": 300 } ],
              "DesktopWidgets": [ { "Kind": "Clock", "Left": 1, "Top": 2 }, { "Kind": "Clock", "Left": 3, "Top": 4 }, { "Kind": 99, "Left": 0, "Top": 0 } ] }"#,
        );
        let [a] = &s.groups[..] else { panic!("{:?}", s.groups) };
        assert_eq!((a.id.as_str(), a.title.as_str(), a.left, a.top, a.width, a.height), ("a", "Work", 24.0, 10.0, MINIMUM_WIDTH, 2000.0));
        assert_eq!(a.items, ["C:\\x", "C:\\y"]);
        assert_eq!(s.widgets[..], [DesktopWidget { kind: DesktopWidgetKind::Clock, left: 1.0, top: 2.0, scale: None }]);
        assert!(!s.arrange.0 && s.wallpaper.0.is_none());
    }

    #[test]
    fn one_bad_value_costs_only_itself() {
        let s = load(
            r#"{ "DesktopArrange": "yes", "LiveWallpaper": 5, "DesktopGroups": [ 4, null, "x",
                { "Id": "b", "Title": 3, "Folder": "  ", "Items": "none", "Left": "far", "Top": 12.5, "Width": 300, "RolledUp": 1, "Scale": 0, "Later": {} } ],
              "DesktopWidgets": [ { "Kind": "Weather", "Left": 1, "Top": 2 }, { "Kind": "network", "Left": [], "Top": 2 }, { "Kind": 1 } ] }"#,
        );
        assert_eq!(s.groups[..], [DesktopGroup { title: "Group".into(), top: 12.5, width: 300.0, ..group("b") }]);
        assert_eq!(
            s.widgets.iter().map(|w| (w.kind, w.left, w.top)).collect::<Vec<_>>(),
            [(DesktopWidgetKind::Network, 24.0, 2.0), (DesktopWidgetKind::System, 24.0, 24.0)]
        );
        for broken in ["{}", r#"{ "DesktopGroups": {}, "DesktopWidgets": null, "DesktopArrange": null, "LiveWallpaper": "  " }"#] {
            assert_eq!(load(broken), DesktopSettings::default());
        }
        // Each key on its own, as the app reads them.
        assert_eq!(serde_json::from_str::<DesktopGroups>("7").unwrap(), DesktopGroups::default());
        assert_eq!(serde_json::from_str::<LiveWallpaper>(r#""C:\\a.mp4""#).unwrap().0.as_deref(), Some("C:\\a.mp4"));
        assert!(serde_json::from_str::<DesktopArrange>("true").unwrap().0);
    }

    #[test]
    fn limits_hold() {
        let long = "x".repeat(MAXIMUM_PATH + 1);
        let items: Vec<String> = (0..300).map(|i| format!("C:\\{i}")).collect();
        let groups: Vec<Value> = (0..30)
            .map(|i| serde_json::json!({ "Id": i.to_string(), "Title": "é".repeat(200), "Folder": &long, "Items": &items }))
            .collect();
        let s = load(&serde_json::json!({ "DesktopGroups": groups, "LiveWallpaper": &long }).to_string());
        assert_eq!(s.groups.len(), MAXIMUM_GROUPS);
        assert!(s.groups.iter().all(|g| g.folder.is_none() && g.items.len() == MAXIMUM_ITEMS && g.title.chars().count() == MAXIMUM_TITLE));
        assert_eq!(s.wallpaper.0, None);
        // A letter of two units is kept or dropped whole.
        assert_eq!(clean_title(&("x".repeat(99) + "😀")).unwrap(), "x".repeat(99));
    }

    #[test]
    fn written_as_the_older_version_reads_it() {
        let settings = DesktopSettings {
            groups: DesktopGroups(vec![DesktopGroup { items: vec!["C:\\Grüße.txt".into()], ..group("a") }]),
            widgets: DesktopWidgets(vec![DesktopWidget { kind: DesktopWidgetKind::System, left: 1.5, top: 2.0, scale: Some(1.25) }]),
            arrange: DesktopArrange(true),
            wallpaper: LiveWallpaper(None),
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            json,
            r#"{"DesktopGroups":[{"Id":"a","Title":"Work","Folder":null,"Items":["C:\\Grüße.txt"],"Left":24.0,"Top":24.0,"Width":280.0,"Height":220.0,"RolledUp":false}],"DesktopWidgets":[{"Kind":"System","Left":1.5,"Top":2.0,"Scale":1.25}],"DesktopArrange":true,"LiveWallpaper":null}"#
        );
        assert_eq!(load(&json), settings);
    }

    #[test]
    fn edits_change_only_what_they_name() {
        let mut s = DesktopSettings {
            groups: DesktopGroups(vec![group("a"), DesktopGroup { folder: Some("C:\\F".into()), rolled_up: true, ..group("f") }]),
            widgets: DesktopWidgets(vec![DesktopWidget { kind: DesktopWidgetKind::Clock, left: 0.0, top: 0.0, scale: None }]),
            ..Default::default()
        };
        let mut edit = |edit: Edit| edit.apply(&mut s);
        edit(Edit::ItemsAdded { id: "a".into(), paths: vec!["C:\\one".into(), "c:\\ONE".into(), " ".into(), "C:\\two".into()] });
        edit(Edit::ItemsAdded { id: "f".into(), paths: vec!["C:\\one".into()] });
        edit(Edit::ItemRemoved { id: "a".into(), path: "C:\\TWO".into() });
        edit(Edit::GroupRenamed { id: "a".into(), title: "  New ".into() });
        edit(Edit::GroupRenamed { id: "f".into(), title: "  ".into() });
        edit(Edit::GroupPlaced { id: "f".into(), left: 5.0, top: 6.0, width: 10.0, height: 34.0, scale: 2.0 });
        edit(Edit::WidgetPlaced { kind: DesktopWidgetKind::Clock, left: 7.0, top: 8.0, scale: 1.0 });
        edit(Edit::GroupRolled { id: "gone".into(), up: true });
        edit(Edit::Arrange(true));
        assert_eq!(s.groups[0], DesktopGroup { title: "New".into(), items: vec!["C:\\one".into()], ..group("a") });
        let f = &s.groups[1];
        assert_eq!(
            (f.left, f.top, f.width, f.height, f.scale),
            (5.0, 6.0, MINIMUM_WIDTH, DEFAULT_HEIGHT, Some(2.0)),
            "it opens to its old height"
        );
        assert_eq!((f.title.as_str(), f.items.len()), ("Work", 0), "a folder group has no list");
        assert_eq!((s.widgets[0].left, s.widgets[0].scale, s.arrange.0), (7.0, Some(1.0), true));

        let many: Vec<String> = (0..500).map(|i| format!("C:\\{i}")).collect();
        Edit::ItemsAdded { id: "a".into(), paths: many }.apply(&mut s);
        assert_eq!(s.groups[0].items.len(), MAXIMUM_ITEMS);
        assert_eq!(s.clone().without_group("a").groups.len(), 1);
        assert_eq!(s.clone().without_widget(DesktopWidgetKind::Clock).widgets.len(), 0);
        assert_eq!(s.with_wallpaper(Some("C:\\v.mp4")).wallpaper.0.as_deref(), Some("C:\\v.mp4"));
    }

    #[test]
    fn the_page_says_what_a_group_holds() {
        let with = |count: usize| DesktopGroup { items: vec![String::new(); count], ..group("a") }.detail();
        assert_eq!((with(1).as_str(), with(3).as_str()), ("1 item", "3 items"));
        assert_eq!(DesktopGroup { folder: Some("C:\\F".into()), ..group("a") }.detail(), "C:\\F");
    }
}

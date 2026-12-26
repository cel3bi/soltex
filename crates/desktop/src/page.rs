//! What the Desktop page says and does.

use crate::layout;
use crate::model::{DEFAULT_HEIGHT, DEFAULT_WIDTH, DesktopGroup, DesktopSettings, DesktopWidget, DesktopWidgetKind, MAXIMUM_GROUPS};
use crate::screen;

pub const GROUPS_ABOUT: &str = "Show a folder's files, or your own shortcuts, in a box on the desktop.";
pub const NEW_GROUP: &str = "New group";
pub const ARRANGE: &str = "Move and resize groups and widgets";
pub const SHOW_ICONS: &str = "Show desktop icons";
pub const ICONS_NOT_CHANGED: &str = "The desktop was not found, so the icons were not changed.";
/// For the dialog that chooses a video.
pub const VIDEO_FILES: [&str; 5] = ["mp4", "wmv", "mov", "m4v", "avi"];

impl DesktopSettings {
    /// These settings with a group for `folder`, or without one an empty list, in the first free place of the main
    /// display. Unchanged when there are as many as there can be.
    #[must_use]
    pub fn with_new_group(mut self, folder: Option<&str>) -> Self {
        if self.groups.len() >= MAXIMUM_GROUPS {
            return self;
        }
        let (left, top, scale) = layout::group_spot(&self, &screen::displays());
        let name = folder.map(crate::items::label).filter(|name| !name.trim().is_empty());
        let group = DesktopGroup {
            id: new_id(),
            title: NEW_GROUP.to_owned(),
            folder: folder.map(str::to_owned),
            items: Vec::new(),
            left,
            top,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            rolled_up: false,
            scale: Some(scale),
        };
        let id = group.id.clone();
        self.groups.0.push(group);
        match name {
            Some(name) => self.with_title(&id, &name),
            None => self,
        }
    }

    /// These settings with a widget down the right edge of the main display. Unchanged when it is there already.
    #[must_use]
    pub fn with_widget(mut self, kind: DesktopWidgetKind) -> Self {
        if !self.widgets.shows(kind) {
            let (left, top, scale) = layout::widget_spot(&self, &screen::displays());
            self.widgets.0.push(DesktopWidget { kind, left, top, scale: Some(scale) });
        }
        self
    }

    /// Whether another group fits.
    pub fn can_add_group(&self) -> bool {
        self.groups.len() < MAXIMUM_GROUPS
    }
}

/// 32 hexadecimal digits, as every group has had.
fn new_id() -> String {
    let id = unsafe { windows::Win32::System::Com::CoCreateGuid() }.map_or_else(
        // Never seen to fail. The time tells groups apart as well.
        |_| std::time::UNIX_EPOCH.elapsed().map_or(0, |time| time.as_nanos()),
        |id| id.to_u128(),
    );
    format!("{id:032x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_groups_and_widgets_get_a_place_of_their_own() {
        let settings = DesktopSettings::default().with_new_group(None).with_new_group(Some(r"C:\Users\Public\Pictures"));
        let (list, folder) = (&settings.groups[0], &settings.groups[1]);
        assert_eq!((list.title.as_str(), list.folder.as_deref(), list.items.len()), ("New group", None, 0));
        assert_eq!((folder.title.as_str(), folder.folder.as_deref()), ("Pictures", Some(r"C:\Users\Public\Pictures")));
        assert!(list.id.len() == 32 && list.id.bytes().all(|digit| digit.is_ascii_hexdigit()) && list.id != folder.id);
        assert_ne!((list.left, list.top), (folder.left, folder.top));
        assert_eq!((list.width, list.height, list.rolled_up), (280.0, 220.0, false));

        let settings =
            settings.with_widget(DesktopWidgetKind::Clock).with_widget(DesktopWidgetKind::Clock).with_widget(DesktopWidgetKind::System);
        assert_eq!(settings.widgets.len(), 2);
        assert_ne!(settings.widgets[0].top, settings.widgets[1].top);

        let full = (0..30).fold(settings, |settings, _| settings.with_new_group(None));
        assert!(full.groups.len() == MAXIMUM_GROUPS && !full.can_add_group());
        assert_eq!(DesktopSettings::default().with_new_group(Some("D:\\")).groups[0].title, "D:");
    }
}

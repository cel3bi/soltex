//! Desktop groups, widgets and video wallpaper: what Soltex shows on the desktop itself.
//!
//! [`DesktopService`] shows what [`DesktopSettings`] ask for, in windows of its own without any UI framework. The app
//! gives it the settings and a few callbacks, and reads [`DesktopService::snapshot`] for its Desktop page.

mod access;
mod desk;
mod drop;
mod group;
mod items;
mod layout;
mod look;
mod model;
mod page;
mod paint;
mod player;
mod rename;
mod screen;
mod service;
#[cfg(test)]
mod testing;
mod tip;
mod wallpaper;
mod words;

pub use items::icon_of;
pub use look::{DesktopLook, DesktopMode};
pub use model::{
    DEFAULT_HEIGHT, DEFAULT_WIDTH, DesktopArrange, DesktopGroup, DesktopGroups, DesktopSettings, DesktopWidget, DesktopWidgetKind,
    DesktopWidgets, LiveWallpaper, MAXIMUM_GROUPS, MAXIMUM_ITEMS, MAXIMUM_PATH, MAXIMUM_SIZE, MAXIMUM_TITLE, MINIMUM_HEIGHT, MINIMUM_WIDTH,
};
pub use page::{ARRANGE, GROUPS_ABOUT, ICONS_NOT_CHANGED, NEW_GROUP, SHOW_ICONS, VIDEO_FILES};
pub use paint::Icon;
pub use screen::{desktop_icons_hidden, set_desktop_icons_hidden};
pub use service::{DesktopCallbacks, DesktopService, DesktopStatus, GroupProblem, Readings};
pub use wallpaper::WallpaperStatus;

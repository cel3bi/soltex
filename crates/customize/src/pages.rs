//! Which settings go on which page, in which sections. The pages add their own rows for what isn't a registry value; a
//! [`Panel`] marks where.

use crate::catalog::{Group, Setting, settings};

/// A page with Windows settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Taskbar,
    Start,
    FileExplorer,
    Appearance,
    Multitasking,
    Desktop,
    Privacy,
}

/// Rows the app draws itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Panel {
    TaskbarLook,
    TaskbarDetails,
    /// One row before the section's settings: "Automatically hide the taskbar", which Windows keeps itself.
    AutoHide,
    StartFolders,
    DarkModeSchedule,
    PointerScheme,
    DesktopGroups,
    DesktopWidgets,
    DesktopLayout,
    LiveWallpaper,
}

#[derive(Clone, Debug)]
pub struct Section {
    pub heading: &'static str,
    /// Small text next to the heading, naming the app that inspired the section.
    pub credit: Option<&'static str>,
    /// Shown above the settings.
    pub panel: Option<Panel>,
    pub settings: Vec<&'static Setting>,
}

/// What goes under a heading.
enum Rows {
    Ids(&'static [&'static str]),
    Group(Group),
    None,
}

type Layout = &'static [(&'static str, Option<&'static str>, Option<Panel>, Rows)];

impl Page {
    pub const ALL: [Self; 7] =
        [Self::Taskbar, Self::Start, Self::FileExplorer, Self::Appearance, Self::Multitasking, Self::Desktop, Self::Privacy];

    pub fn title(self) -> &'static str {
        match self {
            Self::Taskbar => "Taskbar",
            Self::Start => "Start",
            Self::FileExplorer => "File Explorer",
            Self::Appearance => "Appearance",
            Self::Multitasking => "Multitasking",
            Self::Desktop => "Desktop",
            Self::Privacy => "Privacy",
        }
    }

    /// Windows Settings' own page for this area.
    pub fn settings_uri(self) -> Option<&'static str> {
        match self {
            Self::Taskbar => Some("ms-settings:taskbar"),
            Self::Start => Some("ms-settings:personalization-start"),
            // Windows Settings has no File Explorer page; its File Explorer options are under System › Advanced.
            Self::FileExplorer => Some("ms-settings:developers"),
            Self::Appearance => Some("ms-settings:personalization-colors"),
            Self::Multitasking => Some("ms-settings:multitasking"),
            Self::Desktop => None,
            Self::Privacy => Some("ms-settings:privacy-general"),
        }
    }

    fn groups(self) -> &'static [Group] {
        match self {
            Self::Taskbar => &[Group::Taskbar],
            Self::Start => &[Group::StartAndSearch],
            Self::FileExplorer => &[Group::FileExplorer],
            Self::Appearance => &[Group::Appearance, Group::DesktopIcons],
            Self::Multitasking => &[Group::Multitasking, Group::Input, Group::Gaming],
            Self::Desktop => &[],
            Self::Privacy => &[Group::Privacy, Group::TipsAndSuggestions],
        }
    }

    fn layout(self) -> Layout {
        match self {
            Self::Taskbar => &[
                ("Look", Some("Inspired by TranslucentTB"), Some(Panel::TaskbarLook), Rows::None),
                ("Details", Some("Inspired by Windhawk mods"), Some(Panel::TaskbarDetails), Rows::None),
                (
                    "Behavior",
                    None,
                    Some(Panel::AutoHide),
                    Rows::Ids(&[
                        "taskbar.alignment",
                        "taskbar.search",
                        "taskbar.taskview",
                        "taskbar.widgets",
                        "taskbar.endtask",
                        "taskbar.desktopcorner",
                        "taskbar.animations",
                    ]),
                ),
                (
                    "App buttons and clock",
                    None,
                    None,
                    Rows::Ids(&["taskbar.combine", "taskbar.badges", "taskbar.flashing", "taskbar.seconds"]),
                ),
                ("Multiple displays", None, None, Rows::Ids(&["taskbar.alldisplays", "taskbar.mmmode", "taskbar.combineother"])),
            ],
            Self::Start => &[
                (
                    "Start menu",
                    None,
                    None,
                    Rows::Ids(&[
                        "start.layout",
                        "start.recommendations",
                        "start.recentfiles",
                        "start.accountnotifications",
                        "start.trackapps",
                    ]),
                ),
                ("Search", None, None, Rows::Ids(&["search.highlights", "search.cloudpersonal", "search.cloudwork", "search.history"])),
                ("Folders next to the power button", Some("Inspired by Start11"), Some(Panel::StartFolders), Rows::None),
            ],
            Self::FileExplorer => &[
                (
                    "Files and folders",
                    None,
                    None,
                    Rows::Ids(&[
                        "explorer.extensions",
                        "explorer.hidden",
                        "explorer.checkboxes",
                        "explorer.compact",
                        "explorer.fullpath",
                        "explorer.statusbar",
                    ]),
                ),
                (
                    "Home",
                    None,
                    None,
                    Rows::Ids(&["explorer.thispc", "explorer.recent", "explorer.frequent", "explorer.cloudfiles", "explorer.syncads"]),
                ),
                (
                    "Navigation pane",
                    None,
                    None,
                    Rows::Ids(&["explorer.home", "explorer.gallery", "explorer.onedrive", "explorer.expandfolder", "explorer.allfolders"]),
                ),
                ("Menus and windows", None, None, Rows::Ids(&["explorer.classicmenu", "explorer.separateprocess"])),
            ],
            Self::Appearance => &[
                ("Mode and colors", None, None, Rows::Group(Group::Appearance)),
                ("Desktop icons", None, None, Rows::Group(Group::DesktopIcons)),
                ("Automatic dark mode", None, Some(Panel::DarkModeSchedule), Rows::None),
                ("Pointer", None, Some(Panel::PointerScheme), Rows::None),
            ],
            Self::Multitasking => &[
                ("Snap and windows", None, None, Rows::Group(Group::Multitasking)),
                ("Keyboard, mouse and clipboard", None, None, Rows::Group(Group::Input)),
                ("Gaming", None, None, Rows::Group(Group::Gaming)),
            ],
            Self::Desktop => &[
                ("Groups", Some("Inspired by Fences"), Some(Panel::DesktopGroups), Rows::None),
                ("Widgets", Some("Inspired by Rainmeter"), Some(Panel::DesktopWidgets), Rows::None),
                ("Layout", None, Some(Panel::DesktopLayout), Rows::None),
                ("Live wallpaper", Some("Inspired by DeskScapes"), Some(Panel::LiveWallpaper), Rows::None),
            ],
            Self::Privacy => &[
                ("Data and ads", None, None, Rows::Group(Group::Privacy)),
                ("Tips and suggestions", None, None, Rows::Group(Group::TipsAndSuggestions)),
            ],
        }
    }

    /// The page's settings, in catalogue order.
    pub fn settings(self) -> impl Iterator<Item = &'static Setting> {
        self.groups().iter().flat_map(|group| settings().iter().filter(move |s| s.group == *group))
    }

    /// The page from top to bottom. A setting no section names comes last in the last section with settings, so none can go
    /// missing.
    pub fn sections(self) -> Vec<Section> {
        let mut rest: Vec<&'static Setting> = self.settings().collect();
        let mut sections = Vec::new();
        let mut last = None;
        for (index, (heading, credit, panel, rows)) in self.layout().iter().enumerate() {
            let settings = match rows {
                Rows::Ids(ids) => ids.iter().filter_map(|id| rest.iter().position(|s| s.id == *id).map(|at| rest.remove(at))).collect(),
                Rows::Group(group) => rest.extract_if(.., |s| s.group == *group).collect(),
                Rows::None => Vec::new(),
            };
            if !matches!(rows, Rows::None) {
                last = Some(index);
            }
            sections.push(Section { heading, credit: *credit, panel: *panel, settings });
        }
        if let Some(last) = last {
            sections[last].settings.append(&mut rest);
        }
        sections
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_setting_is_on_exactly_one_page_and_explained() {
        let placed: Vec<&str> = Page::ALL.iter().flat_map(|p| p.sections()).flat_map(|s| s.settings).map(|s| s.id).collect();
        assert_eq!(placed.len(), settings().len());
        assert_eq!(placed.iter().collect::<HashSet<_>>().len(), placed.len());
        for setting in settings() {
            // The desktop icon rows say it all in their title.
            assert_eq!(setting.hint.is_empty(), setting.group == Group::DesktopIcons, "{}", setting.id);
            assert!(setting.hint.is_empty() || (setting.hint.ends_with('.') && setting.hint.len() <= 130), "{}", setting.id);
        }
    }

    #[test]
    fn layouts_name_only_settings_of_their_page() {
        for page in Page::ALL {
            let on_page: HashSet<&str> = page.settings().map(|s| s.id).collect();
            for (heading, _, panel, rows) in page.layout() {
                match rows {
                    Rows::Ids(ids) => {
                        assert!(ids.iter().all(|id| on_page.contains(id)), "{heading} names a setting of another page");
                        // Nothing is appended by accident: the layouts list everything.
                        let section = page.sections().into_iter().find(|s| s.heading == *heading).unwrap();
                        assert_eq!(section.settings.iter().map(|s| s.id).collect::<Vec<_>>(), *ids);
                    }
                    Rows::Group(group) => assert!(page.groups().contains(group) && panel.is_none()),
                    Rows::None => assert!(panel.is_some(), "{heading} would be empty"),
                }
            }
            assert!(page.sections().iter().all(|s| s.heading != page.title()), "a heading repeats the title of {page:?}");
        }
        assert_eq!(Page::Taskbar.sections()[2].panel, Some(Panel::AutoHide));
        assert!(Page::Desktop.settings().next().is_none());
    }
}

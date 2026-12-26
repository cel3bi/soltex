//! Everyday Windows options: taskbar, Start, File Explorer, appearance, desktop icons, multitasking, keyboard and mouse,
//! gaming. Each is a value the Windows Settings app or File Explorer writes itself.

use crate::catalog::{ADVANCED, Choice, EXPLORER, Group, Setting, TakesEffect, Target};
use crate::value::RegistryValue::{self, Absent, Dword};

const TASKBAR_DEVELOPER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings";
const SEARCH: &str = r"Software\Microsoft\Windows\CurrentVersion\Search";
const CABINET: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\CabinetState";
const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const DWM: &str = r"Software\Microsoft\Windows\DWM";
const DESKTOP: &str = r"Control Panel\Desktop";
const MOUSE: &str = r"Control Panel\Mouse";
const CLASSIC_MENU: &str = r"Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\InprocServer32";
const GALLERY_PIN: &str = r"Software\Classes\CLSID\{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}";
const HOME_PIN: &str = r"Software\Classes\CLSID\{f874310e-b6b7-47dc-bc84-b9e6b38f5903}";
const ONEDRIVE_PIN: &str = r"Software\Classes\CLSID\{018D5C66-4533-4307-9B53-224DE2ED1FE6}";
const PINNED: &str = "System.IsPinnedToNameSpaceTree";
const ACCESSIBILITY: &str = r"Control Panel\Accessibility";
const STICKY_KEYS: &str = r"Control Panel\Accessibility\StickyKeys";
const FILTER_KEYS: &str = r"Control Panel\Accessibility\Keyboard Response";
const TOGGLE_KEYS: &str = r"Control Panel\Accessibility\ToggleKeys";
/// One number per desktop icon, named by the icon's class id: 0 shows it, 1 hides it.
const DESKTOP_ICONS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel";
const GAME_BAR: &str = r"Software\Microsoft\GameBar";

/// The accessibility flag that lets the keyboard shortcut turn the feature on (SKF_, FKF_ and TKF_HOTKEYACTIVE).
const SHORTCUT: i32 = 0x4;

fn text(value: &str) -> RegistryValue {
    RegistryValue::text(value)
}

fn row(group: Group, id: &'static str, title: &'static str, hint: &'static str, targets: Vec<Target>, choices: Vec<Choice>) -> Setting {
    Setting {
        id,
        group,
        title,
        hint,
        effect: "",
        tradeoff: "",
        takes_effect: TakesEffect::Immediately,
        in_profile: false,
        targets,
        policies: Vec::new(),
        minimum_build: 0,
        source: "TW",
        is_switch: choices.len() == 2 && choices[0].label == "Off",
        choices,
        note: None,
    }
}

/// A switch over one value.
struct Switch {
    at: (&'static str, &'static str),
    on: RegistryValue,
    off: RegistryValue,
    implied: RegistryValue,
}

fn switch(group: Group, id: &'static str, title: &'static str, hint: &'static str, value: Switch) -> Setting {
    let Switch { at: (path, name), on, off, implied } = value;
    let target = Target { path, name, profile: implied.clone(), implied: Some(implied), mask: 0 };
    row(group, id, title, hint, vec![target], vec![Choice { label: "Off", values: vec![off] }, Choice { label: "On", values: vec![on] }])
}

/// A switch stored as 1 (on) or 0 (off).
fn flag(at: (&'static str, &'static str), implied: i32) -> Switch {
    Switch { at, on: Dword(1), off: Dword(0), implied: Dword(implied) }
}

/// A switch stored the other way round: 0 is on, 1 is off.
fn inverse(at: (&'static str, &'static str), implied: i32) -> Switch {
    Switch { at, on: Dword(0), off: Dword(1), implied: Dword(implied) }
}

/// Several named options over one value.
fn list(
    group: Group,
    id: &'static str,
    title: &'static str,
    hint: &'static str,
    at: (&'static str, &'static str),
    implied: RegistryValue,
    options: &[(&'static str, RegistryValue)],
) -> Setting {
    let target = Target { path: at.0, name: at.1, profile: implied.clone(), implied: Some(implied), mask: 0 };
    let choices = options.iter().map(|(label, value)| Choice { label, values: vec![value.clone()] }).collect();
    row(group, id, title, hint, vec![target], choices)
}

/// A switch over the shortcut bit of a flags number Windows stores as decimal text. `implied` is the whole number Windows
/// assumes while none is stored; the other bits, such as whether the feature itself is on, are kept.
fn shortcut(id: &'static str, title: &'static str, hint: &'static str, path: &'static str, implied: &str) -> Setting {
    let target = Target { path, name: "Flags", profile: Dword(SHORTCUT), implied: Some(text(implied)), mask: SHORTCUT };
    let choices = vec![Choice { label: "Off", values: vec![Dword(0)] }, Choice { label: "On", values: vec![Dword(SHORTCUT)] }];
    row(Group::Input, id, title, hint, vec![target], choices).after(TakesEffect::SignOut)
}

/// A switch over several values that change together.
fn together(group: Group, id: &'static str, title: &'static str, hint: &'static str, values: [(Target, RegistryValue); 2]) -> Setting {
    let on = values.iter().map(|(target, _)| target.profile.clone()).collect();
    let (targets, off) = values.into_iter().unzip();
    row(group, id, title, hint, targets, vec![Choice { label: "Off", values: off }, Choice { label: "On", values: on }])
}

impl Setting {
    fn after(mut self, takes_effect: TakesEffect) -> Self {
        self.takes_effect = takes_effect;
        self
    }

    fn since(mut self, build: u32) -> Self {
        self.minimum_build = build;
        self
    }

    /// Puts the setting in the De-Windows profile, which picks this option.
    fn profile(mut self, choice: usize) -> Self {
        self.in_profile = true;
        for (target, value) in self.targets.iter_mut().zip(&self.choices[choice].values) {
            target.profile = value.clone();
        }
        self
    }

    fn remark(mut self, note: &'static str) -> Self {
        self.note = Some(note);
        self
    }
}

const OFF: usize = 0;
const ON: usize = 1;

pub(crate) fn all() -> Vec<Setting> {
    [taskbar(), start(), explorer(), appearance(), desktop_icons(), multitasking(), input(), gaming()].into_iter().flatten().collect()
}

fn taskbar() -> Vec<Setting> {
    let combine = [("Always", Dword(0)), ("When taskbar is full", Dword(1)), ("Never", Dword(2))];
    vec![
        list(
            Group::Taskbar,
            "taskbar.alignment",
            "Alignment",
            "Where the Start button and your apps sit on the taskbar.",
            (ADVANCED, "TaskbarAl"),
            Dword(1),
            &[("Left", Dword(0)), ("Center", Dword(1))],
        )
        .since(22000),
        list(
            Group::Taskbar,
            "taskbar.search",
            "Search",
            "How search appears on the taskbar: a box, a button with a label, an icon or nothing.",
            (SEARCH, "SearchboxTaskbarMode"),
            Absent,
            &[
                ("Windows default", Absent),
                ("Hide", Dword(0)),
                ("Icon only", Dword(1)),
                ("Search box", Dword(2)),
                ("Icon and label", Dword(3)),
            ],
        )
        .profile(2),
        switch(
            Group::Taskbar,
            "taskbar.taskview",
            "Task view",
            "The button that shows all your open windows and desktops.",
            flag((ADVANCED, "ShowTaskViewButton"), 1),
        ),
        switch(
            Group::Taskbar,
            "taskbar.widgets",
            "Widgets",
            "The weather and news button and its board.",
            flag((ADVANCED, "TaskbarDa"), 1),
        )
        .since(22000)
        .profile(OFF),
        list(
            Group::Taskbar,
            "taskbar.combine",
            "Combine buttons and hide labels",
            "When windows of one app share a button, and whether buttons show their names.",
            (ADVANCED, "TaskbarGlomLevel"),
            Dword(0),
            &combine,
        ),
        switch(
            Group::Taskbar,
            "taskbar.alldisplays",
            "Show taskbar on all displays",
            "A taskbar on every display, not only the main one.",
            flag((ADVANCED, "MMTaskbarEnabled"), 1),
        ),
        list(
            Group::Taskbar,
            "taskbar.mmmode",
            "Show my taskbar apps on",
            "Which taskbars show the buttons of your open windows.",
            (ADVANCED, "MMTaskbarMode"),
            Dword(0),
            &[("All taskbars", Dword(0)), ("Main and the window's taskbar", Dword(1)), ("The window's taskbar only", Dword(2))],
        ),
        list(
            Group::Taskbar,
            "taskbar.combineother",
            "Combine on other displays",
            "Combine buttons and hide labels, for the taskbars on your other displays.",
            (ADVANCED, "MMTaskbarGlomLevel"),
            Dword(0),
            &combine,
        ),
        switch(
            Group::Taskbar,
            "taskbar.endtask",
            "End task on right-click",
            "Adds End task to an app button's right-click menu, to close an app that stopped responding.",
            flag((TASKBAR_DEVELOPER, "TaskbarEndTask"), 0),
        )
        .since(22631)
        .profile(ON),
        switch(
            Group::Taskbar,
            "taskbar.seconds",
            "Seconds in the clock",
            "The taskbar clock counts seconds. Uses a little more power.",
            flag((ADVANCED, "ShowSecondsInSystemClock"), 0),
        )
        .since(22621),
        switch(
            Group::Taskbar,
            "taskbar.badges",
            "Badges on app icons",
            "Small counts and alerts on app buttons, such as unread mail.",
            flag((ADVANCED, "TaskbarBadges"), 1),
        ),
        switch(
            Group::Taskbar,
            "taskbar.flashing",
            "Flashing app icons",
            "App buttons flash when an app needs your attention.",
            flag((ADVANCED, "TaskbarFlashing"), 1),
        )
        .since(22621),
        switch(
            Group::Taskbar,
            "taskbar.desktopcorner",
            "Show desktop in the far corner",
            "Click the far end of the taskbar to show the desktop.",
            flag((ADVANCED, "TaskbarSd"), 1),
        )
        .since(22621),
        switch(
            Group::Taskbar,
            "taskbar.animations",
            "Taskbar animations",
            "Buttons slide and fade as apps open and close.",
            flag((ADVANCED, "TaskbarAnimations"), 1),
        )
        .after(TakesEffect::ExplorerRestart),
    ]
}

fn start() -> Vec<Setting> {
    // The redesigned Start of late 2025 ignores this, and which Start a PC shows can't be told reliably, so it stays out
    // of the De-Windows profile.
    vec![
        list(
            Group::StartAndSearch,
            "start.layout",
            "Layout",
            "How Start shares its space between your pins and recommendations.",
            (ADVANCED, "Start_Layout"),
            Dword(0),
            &[("Default", Dword(0)), ("More pins", Dword(1)), ("More recommendations", Dword(2))],
        )
        .since(22621)
        .after(TakesEffect::NextStartOpen)
        .remark("Only the classic Start menu uses this; the redesigned Start menu ignores it."),
    ]
}

fn explorer() -> Vec<Setting> {
    let pane = |id, title, hint, path| {
        let value = Switch { at: (path, PINNED), on: Absent, off: Dword(0), implied: Dword(1) };
        switch(Group::FileExplorer, id, title, hint, value).since(22621).after(TakesEffect::ExplorerRestart)
    };
    vec![
        switch(
            Group::FileExplorer,
            "explorer.extensions",
            "File name extensions",
            "Shows the end of file names, such as .pdf or .exe, so you can tell files apart.",
            inverse((ADVANCED, "HideFileExt"), 1),
        )
        .profile(ON),
        switch(
            Group::FileExplorer,
            "explorer.hidden",
            "Hidden files and folders",
            "Shows files and folders that are marked hidden.",
            Switch { at: (ADVANCED, "Hidden"), on: Dword(1), off: Dword(2), implied: Dword(2) },
        ),
        list(
            Group::FileExplorer,
            "explorer.thispc",
            "Open File Explorer to",
            "The page a new File Explorer window opens on.",
            (ADVANCED, "LaunchTo"),
            Dword(2),
            &[("Home", Dword(2)), ("This PC", Dword(1))],
        ),
        switch(
            Group::FileExplorer,
            "explorer.classicmenu",
            "Classic right-click menu",
            "Right-click shows the full menu at once, without “Show more options”.",
            Switch { at: (CLASSIC_MENU, ""), on: text(""), off: Absent, implied: Absent },
        )
        .since(22000)
        .after(TakesEffect::ExplorerRestart)
        .profile(ON),
        switch(
            Group::FileExplorer,
            "explorer.checkboxes",
            "Item check boxes",
            "A check box on every item, to pick several with the mouse.",
            flag((ADVANCED, "AutoCheckSelect"), 0),
        ),
        switch(
            Group::FileExplorer,
            "explorer.compact",
            "Compact view",
            "Less space between items in lists.",
            flag((ADVANCED, "UseCompactMode"), 0),
        ),
        switch(
            Group::FileExplorer,
            "explorer.fullpath",
            "Full path in the title bar",
            "The whole folder path in the window title.",
            flag((CABINET, "FullPath"), 0),
        ),
        switch(
            Group::FileExplorer,
            "explorer.statusbar",
            "Status bar",
            "The item count and selection size at the bottom of the window.",
            flag((ADVANCED, "ShowStatusBar"), 1),
        ),
        switch(
            Group::FileExplorer,
            "explorer.recent",
            "Recent files in Home",
            "Files you opened lately, in Home.",
            flag((EXPLORER, "ShowRecent"), 1),
        ),
        switch(
            Group::FileExplorer,
            "explorer.frequent",
            "Frequent folders in Home",
            "Folders you use often, in Home.",
            flag((EXPLORER, "ShowFrequent"), 1),
        ),
        pane("explorer.home", "Home in the navigation pane", "Home at the top of the navigation pane.", HOME_PIN),
        pane("explorer.gallery", "Gallery in the navigation pane", "Your photo gallery in the navigation pane.", GALLERY_PIN),
        // OneDrive registers this class for the account only, and the item shows only while the value is 1: On writes 1,
        // and a missing value means hidden.
        switch(
            Group::FileExplorer,
            "explorer.onedrive",
            "OneDrive in the navigation pane",
            "Your OneDrive folder in the navigation pane.",
            flag((ONEDRIVE_PIN, PINNED), 0),
        )
        .after(TakesEffect::ExplorerRestart),
        switch(
            Group::FileExplorer,
            "explorer.expandfolder",
            "Expand the navigation pane to the open folder",
            "The navigation pane opens out to the folder you are in.",
            flag((ADVANCED, "NavPaneExpandToCurrentFolder"), 0),
        ),
        switch(
            Group::FileExplorer,
            "explorer.allfolders",
            "Show all folders in the navigation pane",
            "Every folder in the navigation pane, including Control Panel and Recycle Bin.",
            flag((ADVANCED, "NavPaneShowAllFolders"), 0),
        ),
        switch(
            Group::FileExplorer,
            "explorer.separateprocess",
            "Open folder windows in a separate process",
            "Folder windows run apart from the taskbar and desktop, so a stuck window can't freeze them. Uses a little more memory.",
            flag((ADVANCED, "SeparateProcess"), 0),
        )
        .after(TakesEffect::ExplorerRestart),
    ]
}

fn appearance() -> Vec<Setting> {
    let modes = [("Light", Dword(1)), ("Dark", Dword(0))];
    vec![
        list(
            Group::Appearance,
            "appearance.apps",
            "App mode",
            "Light or dark for apps that follow Windows.",
            (PERSONALIZE, "AppsUseLightTheme"),
            Dword(1),
            &modes,
        ),
        // Without a value Windows draws the taskbar and Start dark, unlike apps.
        list(
            Group::Appearance,
            "appearance.windows",
            "Windows mode",
            "Light or dark for the taskbar, Start and notifications.",
            (PERSONALIZE, "SystemUsesLightTheme"),
            Dword(0),
            &modes,
        ),
        switch(
            Group::Appearance,
            "appearance.transparency",
            "Transparency effects",
            "See-through backgrounds in Start, the taskbar and windows.",
            flag((PERSONALIZE, "EnableTransparency"), 1),
        ),
        switch(
            Group::Appearance,
            "appearance.accentstart",
            "Accent color on Start and taskbar",
            "Your accent color on Start, the taskbar and notifications. Needs dark Windows mode.",
            flag((PERSONALIZE, "ColorPrevalence"), 0),
        ),
        switch(
            Group::Appearance,
            "appearance.accenttitle",
            "Accent color on title bars and borders",
            "Your accent color on window title bars and edges.",
            flag((DWM, "ColorPrevalence"), 0),
        ),
        switch(
            Group::Appearance,
            "appearance.scrollbars",
            "Always show scrollbars",
            "Scrollbars stay full size instead of shrinking while you don't use them.",
            inverse((ACCESSIBILITY, "DynamicScrollbars"), 1),
        )
        .after(TakesEffect::AppRestart),
    ]
}

fn desktop_icons() -> Vec<Setting> {
    let icon = |id, title, class, implied| switch(Group::DesktopIcons, id, title, "", inverse((DESKTOP_ICONS, class), implied));
    vec![
        icon("desktop.thispc", "This PC", "{20D04FE0-3AEA-1069-A2D8-08002B30309D}", 1),
        icon("desktop.recyclebin", "Recycle Bin", "{645FF040-5081-101B-9F08-00AA002F954E}", 0),
        icon("desktop.userfiles", "Your user folder", "{59031a47-3f72-44a7-89c5-5595fe6b30ee}", 1),
        icon("desktop.network", "Network", "{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}", 1),
        icon("desktop.controlpanel", "Control Panel", "{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}", 1),
    ]
}

fn multitasking() -> Vec<Setting> {
    vec![
        switch(
            Group::Multitasking,
            "multitasking.snap",
            "Snap windows",
            "Drag a window to an edge or corner of the screen to fill that part.",
            Switch { at: (DESKTOP, "WindowArrangementActive"), on: text("1"), off: text("0"), implied: text("1") },
        )
        .after(TakesEffect::SignOut),
        switch(
            Group::Multitasking,
            "multitasking.snaplayouts",
            "Snap layouts on the maximize button",
            "Layouts to choose from when you point at a window's maximize button.",
            flag((ADVANCED, "EnableSnapAssistFlyout"), 1),
        )
        .since(22000),
        switch(
            Group::Multitasking,
            "multitasking.snapbar",
            "Snap layouts at the top of the screen",
            "Layouts that appear when you drag a window to the top of the screen.",
            flag((ADVANCED, "EnableSnapBar"), 1),
        )
        .since(22621),
        switch(
            Group::Multitasking,
            "multitasking.snapassist",
            "Suggest what to snap next",
            "After you snap a window, offers your other windows to fill the rest.",
            flag((ADVANCED, "SnapAssist"), 1),
        ),
        switch(
            Group::Multitasking,
            "multitasking.shake",
            "Title bar window shake (minimize other windows)",
            "Shake a window by its title bar to minimize all the others.",
            inverse((ADVANCED, "DisallowShaking"), 1),
        ),
        list(
            Group::Multitasking,
            "multitasking.alttab",
            "Alt+Tab shows browser tabs",
            "How many Microsoft Edge tabs Alt+Tab shows next to your windows.",
            (ADVANCED, "MultiTaskingAltTabFilter"),
            Absent,
            &[
                ("Windows default", Absent),
                ("Windows only", Dword(3)),
                ("3 most recent tabs", Dword(2)),
                ("5 most recent tabs", Dword(1)),
                ("20 most recent tabs", Dword(0)),
            ],
        )
        .profile(1),
    ]
}

fn input() -> Vec<Setting> {
    let mouse = |name, on: &str| Target { path: MOUSE, name, profile: text(on), implied: Some(text(on)), mask: 0 };
    vec![
        switch(
            Group::Input,
            "input.clipboard",
            "Clipboard history (Win+V)",
            "Keeps the last things you copied; Win+V pastes any of them.",
            flag((r"Software\Microsoft\Clipboard", "EnableClipboardHistory"), 0),
        ),
        // The id is older than its group; saved setups and journals point at it.
        row(
            Group::Input,
            "multitasking.pointerprecision",
            "Enhance pointer precision",
            "Small, slow mouse movements move the pointer less. Many players turn it off for steady aim.",
            vec![mouse("MouseSpeed", "1"), mouse("MouseThreshold1", "6"), mouse("MouseThreshold2", "10")],
            vec![
                Choice { label: "Off", values: vec![text("0"), text("0"), text("0")] },
                Choice { label: "On", values: vec![text("1"), text("6"), text("10")] },
            ],
        )
        .after(TakesEffect::SignOut),
        switch(
            Group::Input,
            "input.inactivescroll",
            "Scroll inactive windows when hovering over them",
            "The mouse wheel scrolls the window under the pointer, even when it isn't the active one.",
            Switch { at: (DESKTOP, "MouseWheelRouting"), on: Dword(2), off: Dword(0), implied: Dword(2) },
        )
        .after(TakesEffect::SignOut),
        // With nothing stored the shortcuts are on and the features themselves off.
        shortcut(
            "input.stickykeys",
            "Sticky Keys shortcut (press Shift five times)",
            "Pressing Shift five times turns on Sticky Keys. Off stops the prompt during games.",
            STICKY_KEYS,
            "510",
        ),
        shortcut(
            "input.filterkeys",
            "Filter Keys shortcut (hold right Shift for eight seconds)",
            "Holding right Shift for eight seconds turns on Filter Keys.",
            FILTER_KEYS,
            "126",
        ),
        shortcut(
            "input.togglekeys",
            "Toggle Keys shortcut (hold Num Lock for five seconds)",
            "Holding Num Lock for five seconds turns on Toggle Keys.",
            TOGGLE_KEYS,
            "62",
        ),
    ]
}

fn gaming() -> Vec<Setting> {
    let capture = |path, name| (Target { path, name, profile: Dword(1), implied: Some(Dword(1)), mask: 0 }, Dword(0));
    vec![
        // Settings calls this "Allow your controller to open Game Bar"; it has no say over Win+G.
        switch(
            Group::Gaming,
            "gaming.gamebar",
            "Open Game Bar with the controller's Xbox button",
            "The Xbox button on a controller opens Game Bar.",
            flag((GAME_BAR, "UseNexusForGameBarEnabled"), 1),
        ),
        switch(
            Group::Gaming,
            "gaming.gamemode",
            "Game Mode",
            "Gives the game you're playing priority and holds back Windows Update while you play.",
            flag((GAME_BAR, "AutoGameModeEnabled"), 1),
        ),
        // Windows Settings writes both together: the capture service's switch and the account's app capture switch.
        together(
            Group::Gaming,
            "gaming.captures",
            "Game clips and screenshots (Win+Alt+R)",
            "Records clips and screenshots of your games in the background.",
            [
                capture(r"System\GameConfigStore", "GameDVR_Enabled"),
                capture(r"Software\Microsoft\Windows\CurrentVersion\GameDVR", "AppCaptureEnabled"),
            ],
        ),
    ]
}

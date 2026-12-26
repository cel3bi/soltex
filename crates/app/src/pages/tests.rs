//! The pages with a pretend registry: no test changes a Windows setting.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{Key, vec2};
use egui_kittest::kittest::{NodeT, Queryable};
use soltex_customize::{
    ChangeEngine, ChangeJournal, HistoryEntry, Hive, RegistryStore, RegistryValue, SystemAct, SystemItemStatus, SystemResponse,
    SystemResult, SystemState, system_items,
};
use soltex_taskbar::{TaskbarLookKind, TaskbarState, TaskbarStatus, catalog};

use super::Administrator;
use crate::app::App;
use crate::hub::lock;
use crate::settings::Destination;
use crate::shell_tests::{Window, still, window};

#[derive(Default)]
struct Registry {
    values: Mutex<HashMap<String, RegistryValue>>,
    refused: HashSet<&'static str>,
}

impl RegistryStore for Registry {
    fn read(&self, hive: Hive, path: &str, name: &str) -> io::Result<RegistryValue> {
        let found = lock(&self.values).get(&format!("{path}|{name}")).cloned();
        Ok(if hive == Hive::CurrentUser { found.unwrap_or_default() } else { RegistryValue::Absent })
    }
    fn write(&self, path: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
        if self.refused.contains(name) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        lock(&self.values).insert(format!("{path}|{name}"), value.clone());
        Ok(())
    }
}

impl Registry {
    fn value(&self, name: &str) -> RegistryValue {
        lock(&self.values).iter().find(|(key, _)| key.ends_with(&format!("|{name}"))).map(|(_, value)| value.clone()).unwrap_or_default()
    }
}

fn open(page: Destination, refused: &[&'static str]) -> (Window, Arc<Registry>) {
    let registry = Arc::new(Registry { refused: refused.iter().copied().collect(), ..Registry::default() });
    let store = Arc::clone(&registry);
    let window = window(vec2(1120.0, 860.0), still(), Some(page), move |app: &App| {
        let journal = ChangeJournal::open(app.data.join("Customize").join("journal-v1.jsonl")).unwrap();
        app.use_changes(Ok(Arc::new(ChangeEngine::new(store, journal, 26_100, Arc::new(|| {})))));
    });
    (window, registry)
}

impl Window {
    /// Draws until `done`, for what runs on other threads.
    pub fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < end, "still waiting: {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.view.run();
        }
    }
    /// Scrolls there first, as a person has to.
    pub fn click(&mut self, role: Role, name: &str) {
        self.view.get_by_role_and_label(role, name).scroll_to_me();
        self.view.run();
        self.view.get_by_role_and_label(role, name).click();
        self.view.run();
    }
    /// The full name of the first button that starts with `start`.
    fn button_starting(&self, start: &str) -> String {
        let name = |node: egui_kittest::Node<'_>| node.accesskit_node().label().filter(|label| label.starts_with(start));
        self.view.query_all_by_role(Role::Button).find_map(name).unwrap()
    }
    pub fn has(&self, role: Role, name: &str) -> bool {
        self.view.query_by_role_and_label(role, name).is_some()
    }
}

/// Pretends to be the administrator helper: remembers what it was asked and does it.
#[derive(Default)]
struct Helper {
    done: Mutex<Vec<&'static str>>,
}

impl Administrator for Helper {
    fn unavailable(&self) -> Option<&'static str> {
        None
    }
    fn inspect(&self) -> io::Result<Vec<SystemItemStatus>> {
        let done = lock(&self.done);
        let state = |(index, item): (usize, &'static soltex_customize::SystemItem)| {
            let applied = done.contains(&item.id);
            let state = if applied || index == 1 {
                SystemState::Applied
            } else if index == 2 {
                SystemState::Partial
            } else if index % 9 == 8 {
                SystemState::NotPresent
            } else {
                SystemState::NotApplied
            };
            SystemItemStatus { item, state, can_undo: applied }
        };
        Ok(system_items().iter().enumerate().map(state).collect())
    }
    fn run(&self, act: SystemAct, ids: &[&'static str]) -> SystemResponse {
        let mut done = lock(&self.done);
        match act {
            SystemAct::Apply => done.extend(ids),
            SystemAct::Undo => done.retain(|id| !ids.contains(id)),
        }
        let message = if act == SystemAct::Apply { "Done" } else { "Undone" };
        SystemResponse {
            results: ids.iter().map(|id| SystemResult { item_id: (*id).to_owned(), ok: true, message: message.to_owned() }).collect(),
            error: None,
        }
    }
    fn history(&self, _: usize) -> Vec<HistoryEntry> {
        Vec::new()
    }
}

#[test]
fn the_quiet_set_lists_its_changes_and_leaves_out_what_is_unticked() {
    let (mut window, registry) = open(Destination::MyPc, &[]);
    assert!(!window.has(Role::Button, "Undo De-Windows"));
    window.click(Role::Button, "Review De-Windows");
    window.shot("page-home-review");
    let widgets = "Widgets: off";
    window.click(Role::CheckBox, widgets);
    let apply = window.button_starting("Apply ");
    window.view.get_by_role_and_label(Role::Button, &apply).focus();
    window.view.run();
    window.keys(&[Key::Enter]);
    window.until("the set", |w| w.has(Role::Button, "Undo De-Windows"));
    assert_eq!(registry.value("TaskbarDa"), RegistryValue::Absent, "{widgets} was unticked");
    assert_eq!(registry.value("ShowSyncProviderNotifications"), RegistryValue::Dword(0));
    assert!(window.view.get_by_role_and_label(Role::Button, "Review De-Windows").is_focused());
    window.shot("page-home-applied");

    window.click(Role::Button, "Undo De-Windows");
    window.click(Role::Button, "Undo");
    window.until("the undo", |w| !w.has(Role::Button, "Undo De-Windows"));
    assert_eq!(registry.value("ShowSyncProviderNotifications"), RegistryValue::Absent);
}

#[test]
fn the_full_set_asks_the_helper_for_what_is_ticked() {
    let (mut window, _) = open(Destination::Settings, &[]);
    let helper = Arc::new(Helper::default());
    window.app.use_administrator(Arc::clone(&helper) as Arc<dyn Administrator>);
    window.click(Role::Tab, "Home");
    window.until("the state", |w| {
        w.view.query_by_role_and_label(Role::Button, "Review Full De-Windows").is_some_and(|node| !node.accesskit_node().is_disabled())
    });
    window.click(Role::Button, "Review Full De-Windows");
    window.shot("page-home-full");
    let first = &system_items()[0];
    assert!(first.default);
    window.click(Role::CheckBox, first.title);
    let apply = window.button_starting("Apply ");
    window.click(Role::Button, &apply);
    window.until("the helper", |w| w.has(Role::Button, "Undo Full De-Windows"));
    let done = lock(&helper.done).clone();
    assert!(!done.is_empty() && !done.contains(&first.id), "{done:?}");
    assert!(done.iter().all(|id| soltex_customize::system_item(id).unwrap().default), "only what was ticked");
    window.shot("page-home-full-done");
}

#[test]
fn a_switch_changes_windows_and_can_be_undone() {
    let (mut window, registry) = open(Destination::Explorer, &[]);
    window.click(Role::Switch, "File name extensions");
    window.until("the change", |w| w.has(Role::Button, "Undo File name extensions"));
    assert_eq!(registry.value("HideFileExt"), RegistryValue::Dword(0));
    window.shot("page-explorer-changed");

    // From the keyboard, the undo button goes away and the switch takes over.
    window.view.get_by_role_and_label(Role::Button, "Undo File name extensions").focus();
    window.view.run();
    window.keys(&[Key::Enter]);
    window.until("the undo", |w| !w.has(Role::Button, "Undo File name extensions"));
    assert_eq!(registry.value("HideFileExt"), RegistryValue::Absent);
    window.view.run();
    assert!(window.view.get_by_role_and_label(Role::Switch, "File name extensions").is_focused());
}

#[test]
fn a_change_windows_refuses_goes_back_and_says_where_to_go() {
    let (mut window, registry) = open(Destination::Taskbar, &["TaskbarDa"]);
    window.click(Role::Switch, "Widgets");
    window.until("the refusal", |w| w.has(Role::Link, "Windows Settings"));
    assert_eq!(registry.value("TaskbarDa"), RegistryValue::Absent);
    assert!(!window.has(Role::Button, "Undo Widgets"));
    assert!(window.app.events().iter().any(|event| event.text.starts_with("Widgets: ")));
    window.shot("page-taskbar-refused");
}

#[test]
fn quick_clicks_all_count_and_the_last_one_wins() {
    let (mut window, registry) = open(Destination::Taskbar, &[]);
    for name in ["Alignment: Left", "Alignment: Center", "Alignment: Left"] {
        window.click(Role::RadioButton, name);
    }
    window.until("the last choice", |_| registry.value("TaskbarAl") == RegistryValue::Dword(0));
    window.until("the row", |w| w.has(Role::Button, "Undo Alignment"));
    assert_eq!(registry.value("TaskbarAl"), RegistryValue::Dword(0));
}

#[test]
fn explorer_is_restarted_only_when_asked_and_every_page_says_so() {
    let (mut window, _) = open(Destination::Explorer, &[]);
    assert!(!window.has(Role::Button, "Restart File Explorer"));
    window.app.explorer.set(true);
    for page in ["File Explorer", "Taskbar", "Privacy"] {
        window.click(Role::Tab, page);
        assert!(window.has(Role::Button, "Restart File Explorer"), "{page}");
    }
}

#[test]
fn history_lists_changes_and_undoes_them_all() {
    let (mut window, registry) = open(Destination::Explorer, &[]);
    for name in ["File name extensions", "Hidden files and folders"] {
        window.click(Role::Switch, name);
        window.until(name, |w| w.has(Role::Button, &format!("Undo {name}")));
    }
    window.click(Role::Tab, "History");
    window.view.run();
    window.shot("page-history");
    assert!(window.has(Role::Button, "Undo Hidden files and folders"));
    window.click(Role::Button, "Undo all");
    window.shot("page-history-asks");
    window.click(Role::Button, "Cancel");
    assert_eq!(registry.value("Hidden"), RegistryValue::Dword(1));

    window.click(Role::Button, "Undo all");
    // The question's own button comes after the page's.
    window.view.get_all_by_role_and_label(Role::Button, "Undo all").last().unwrap().click();
    window.view.run();
    window.until("both undone", |w| !w.has(Role::Button, "Undo Hidden files and folders"));
    assert_eq!(registry.value("Hidden"), RegistryValue::Absent);
    assert_eq!(registry.value("HideFileExt"), RegistryValue::Absent);
    assert_eq!(window.app.banner().unwrap().text, "2 undone.");
}

#[test]
#[ignore = "takes a picture for the README"]
fn the_taskbar_picture() {
    let (mut window, _) = open(Destination::Taskbar, &[]);
    *lock(&window.app.taskbar_off) = TaskbarStatus { supported: true, accent: 0x00_8C99, ..TaskbarStatus::default() };
    window.view.run();
    window.click(Role::Button, "Open Desktop");
    window.click(Role::ComboBox, "Style");
    window.click(Role::ListBoxOption, "Acrylic");
    window.picture("taskbar", vec2(1120.0, 700.0));
}

#[test]
fn the_taskbar_look_is_saved_as_it_is_chosen() {
    let (mut window, _) = open(Destination::Taskbar, &[]);
    *lock(&window.app.taskbar_off) = TaskbarStatus { supported: true, accent: 0x00_67C0, ..TaskbarStatus::default() };
    window.view.run();
    window.click(Role::Button, "Open Desktop");
    window.click(Role::ComboBox, "Style");
    window.click(Role::ListBoxOption, "Acrylic");
    let look = |window: &Window| window.app.taskbar().look(TaskbarState::Desktop);
    assert_eq!(look(&window).kind, TaskbarLookKind::Acrylic);
    window.view.run();
    window.shot("page-taskbar-look");

    // Windows' accent and the blue of the palette are the same colour here, and still two choices.
    window.click(Role::RadioButton, "Color: Windows accent color");
    assert!(look(&window).use_accent);
    window.click(Role::RadioButton, "Color: Blue");
    assert!(!look(&window).use_accent);
    assert_eq!(look(&window).color & 0xFF_FFFF, 0x00_67C0);

    let before = catalog::opacity(look(&window).color);
    window.view.get_by_role_and_label(Role::Slider, "Opacity").focus();
    window.view.run();
    window.keys(&[Key::ArrowRight, Key::ArrowRight]);
    window.view.run();
    assert_eq!(catalog::opacity(look(&window).color), before + 2);

    // Another state is off until something about it is chosen.
    window.click(Role::Switch, "Change the look when a window is maximized");
    assert!(window.app.taskbar().states.enabled(TaskbarState::MaximizedWindow));
}

#[test]
fn home_shows_readings_protection_and_what_this_pc_is() {
    use soltex_customize::PolicyFinding;
    use soltex_system::{History, Memory, Network, Process, ProtectionSnapshot, Readings, Storage};
    const GIB: u64 = 1 << 30;
    let wave = |middle: f32, swing: f32| (0..60).map(|i| middle + swing * (i as f32 / 5.0).sin()).collect::<Vec<_>>();
    let process = |id: u32, name: &str, cpu, memory| Process { id, name: name.to_owned(), cpu, memory };
    let readings = Readings {
        taken: Some(std::time::SystemTime::now()),
        cpu: Some(23.4),
        memory: Some(Memory { used: 21 * GIB, total: 64 * GIB }),
        storage: Some(Storage { drive: "C:".to_owned(), free: 612 * GIB, total: 1862 * GIB }),
        network: Some(Network { download: 2_400_000, upload: 180_000 }),
        processes: Some(vec![process(4, "Browser", 6.1, 2 * GIB), process(9, "A video editor with a very long name indeed", 3.0, 5 * GIB)]),
        history: History { cpu: wave(24.0, 12.0), memory: wave(33.0, 1.0), download: wave(1.6e6, 9e5), upload: wave(1e5, 5e4) },
    };
    let defender = soltex_system::DefenderStatus {
        mode: Some("Normal".to_owned()),
        antivirus: true,
        real_time: true,
        behavior: true,
        cloud: Some(true),
        tamper_protection: true,
        updated: Some(std::time::SystemTime::now()),
        version: Some("1.403.1.0".to_owned()),
        ..Default::default()
    };
    let health = soltex_system::Health {
        checked: std::time::SystemTime::now(),
        windows: soltex_system::WindowsHealth::Good,
        defender: Some(defender),
    };
    let prepare = |app: &App| {
        let mut made_up = lock(&app.made_up);
        made_up.readings = readings.clone();
        made_up.policies = vec![
            PolicyFinding { feature: "Cloud-delivered protection", effect: "Brand-new malware is caught later." },
            PolicyFinding { feature: "SmartScreen for apps and files", effect: "Windows no longer warns before you run downloads." },
        ];
        made_up.protection = ProtectionSnapshot { good: Some(health.clone()), latest: Some(health.clone()), ..Default::default() };
    };
    let mut wide = window(vec2(1120.0, 1250.0), still(), Some(Destination::MyPc), prepare);
    wide.shot("page-home");
    assert!(wide.view.query_by_label("Processor: 23 %").is_some());
    wide.click(Role::Button, "Open Busiest apps");
    assert!(wide.view.query_by_label_contains("Browser: 6.1% processor").is_some());
    wide.shot("page-home-apps");
    wide.click(Role::Button, "Close Busiest apps");
    wide.click(Role::Button, "Open 2 things could protect you better");
    wide.shot("page-home-protection");
    let mut narrow = window(vec2(460.0, 1500.0), still(), Some(Destination::MyPc), prepare);
    narrow.shot("page-home-narrow");
}

#[test]
fn a_setup_is_exported_and_taken_over_again() {
    use crate::settings::{THEME, ThemePreference};
    let (mut window, _) = open(Destination::Settings, &[]);
    let file = window.app.data.join("setup.json");
    window.app.set(&THEME, ThemePreference::Light);
    lock(&window.app.made_up).picked = vec![file.clone()];
    window.click(Role::Button, "Export your setup");
    window.until("the export", |w| w.app.banner().is_some_and(|banner| banner.text.starts_with("Saved")));
    window.app.set(&THEME, ThemePreference::Dark);

    lock(&window.app.made_up).picked = vec![file.clone()];
    window.click(Role::Button, "Import a setup");
    window.until("the question", |w| w.has(Role::Button, "Import"));
    window.shot("page-settings-import");
    window.click(Role::Button, "Cancel");
    assert_eq!(window.app.settings.get(&THEME), ThemePreference::Dark, "no means no");

    lock(&window.app.made_up).picked = vec![file];
    window.click(Role::Button, "Import a setup");
    window.until("the question", |w| w.has(Role::Button, "Import"));
    window.click(Role::Button, "Import");
    window.until("the import", |w| w.app.banner().is_some_and(|banner| banner.text.starts_with("Imported")));
    assert_eq!(window.app.settings.get(&THEME), ThemePreference::Light);
    assert!(window.app.data.join("Settings").join("app-settings-v1.before-import.json").exists());
}

#[test]
fn automatic_dark_mode_has_two_times_and_takes_over_two_rows() {
    let (mut window, _) = open(Destination::Appearance, &[]);
    assert!(!window.has(Role::ComboBox, "Light from"));
    window.click(Role::Switch, "Switch between light and dark by time of day");
    assert!(window.app.dark_mode().on);
    window.view.get_by_role_and_label(Role::ComboBox, "Dark from").scroll_to_me();
    window.view.run();
    window.shot("page-appearance-dark-mode");
    let before = window.app.dark_mode();
    window.click(Role::ComboBox, "Dark from");
    window.click(Role::ListBoxOption, &before.light_from.label());
    assert_eq!(window.app.dark_mode(), before, "both can't be the same");
    assert_eq!(window.view.query_all_by_label_contains("Set by automatic dark mode").count(), 2);
}

#[test]
fn groups_and_widgets_are_put_on_the_desktop_and_taken_off() {
    let mut window = window(vec2(1120.0, 900.0), still(), Some(Destination::Desktop), |_| {});
    window.shot("page-desktop-empty");
    window.click(Role::Button, "Empty group");
    window.until("the group", |w| w.has(Role::Button, "Rename New group"));
    let folder = window.app.data.clone();
    lock(&window.app.made_up).picked = vec![folder.clone()];
    window.click(Role::Button, "Show a folder\u{2026}");
    window.until("the folder", |w| w.app.desktop().groups.0.len() == 2);
    assert_eq!(window.app.desktop().groups.0[1].folder.as_deref(), folder.to_str());

    window.click(Role::Button, "Rename New group");
    window.until("the box", |w| w.has(Role::TextInput, "Group name"));
    window.view.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
    window.view.run();
    window.view.event(egui::Event::Text("Games".to_owned()));
    window.view.run();
    window.shot("page-desktop-rename");
    window.keys(&[Key::Enter]);
    window.until("the name", |w| w.app.desktop().groups.0[0].title == "Games");

    window.click(Role::Switch, "Clock");
    window.click(Role::Switch, "CPU and memory");
    assert_eq!(window.app.desktop().widgets.0.len(), 2);
    window.click(Role::Switch, soltex_desktop::ARRANGE);
    assert!(window.app.desktop().arrange.0);
    window.shot("page-desktop");

    window.click(Role::Button, "Remove Games");
    assert_eq!(window.app.desktop().groups.0.len(), 1);
    window.click(Role::Button, "Undo");
    assert!(window.app.desktop().groups.0.iter().any(|group| group.title == "Games"));
}

#[test]
fn a_video_becomes_the_wallpaper_and_goes_again() {
    let mut window = window(vec2(460.0, 900.0), still(), Some(Destination::Desktop), |_| {});
    lock(&window.app.made_up).picked = vec![r"C:\Videos\waves.mp4".into()];
    window.click(Role::Button, "Choose video\u{2026}");
    window.until("the video", |w| w.app.desktop().wallpaper.0.as_deref() == Some(r"C:\Videos\waves.mp4"));
    window.shot("page-desktop-narrow");
    window.click(Role::Button, "Remove the video background");
    assert!(window.app.desktop().wallpaper.0.is_none());
}

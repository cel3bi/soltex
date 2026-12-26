//! The Tools page. No test starts a scan, opens RustDesk, or changes a startup app or a shortcut of this PC.

use std::path::PathBuf;
use std::sync::Arc;

use egui::accesskit::Role;
use egui::{Vec2, vec2};
use egui_kittest::kittest::Queryable;
use soltex_system::Security;
use soltex_tools::{KeyRemap, ToolsSnapshot, WindowZonesLayout};

use crate::app::App;
use crate::hub::lock;
use crate::settings::Destination;
use crate::shell_tests::{Window, still, window};

fn open(size: Vec2, prepare: impl FnOnce(&App)) -> Window {
    window(size, still(), Some(Destination::Tools), prepare)
}

/// Opens a list and picks a line from it.
fn pick(window: &mut Window, list: &str, line: &str) {
    window.click(Role::ComboBox, list);
    window.click(Role::ListBoxOption, line);
}

#[test]
fn shortcuts_zones_and_keys_are_saved_as_they_change() {
    let mut window = open(vec2(1120.0, 1000.0), |app| {
        let taken = Some("This shortcut is already used by another app.");
        lock(&app.made_up).tools = ToolsSnapshot { color_picker: taken, ..ToolsSnapshot::default() };
    });
    assert!(window.view.query_by_label_contains("already used by another app").is_some());
    window.click(Role::Switch, "Always on top");
    assert!(!window.app.tools_settings().always_on_top);
    window.click(Role::RadioButton, "Window zones: Wide center");
    assert_eq!(window.app.tools_settings().zones, WindowZonesLayout::Focus);

    window.click(Role::Button, "Add a key remap");
    window.click(Role::Button, "Add a key remap");
    let rows = |window: &Window| window.app.tools_settings().remaps.iter().collect::<Vec<_>>();
    assert!(rows(&window).len() == 2 && rows(&window).iter().all(|row| !row.is_chosen()), "new rows do nothing yet");
    pick(&mut window, "Key 1 acts as", "Esc");
    assert_eq!(rows(&window)[0], KeyRemap { from: 0x14, to: 0x1B });
    pick(&mut window, "Key 2", "Insert");
    assert!(!rows(&window)[1].is_chosen(), "still nothing, with another key");
    pick(&mut window, "Key 2 acts as", "Turned off");
    assert_eq!(rows(&window)[1], KeyRemap { from: 0x2D, to: 0 });
    window.shot("page-tools");

    // One key can't act as two.
    pick(&mut window, "Key 2", "Caps Lock");
    assert_eq!(rows(&window)[1].from, 0x2D);
    assert!(window.app.banner().is_some_and(|banner| banner.text.contains("Caps Lock")));
    window.click(Role::Button, "Remove key 1");
    assert_eq!(rows(&window), [KeyRemap { from: 0x2D, to: 0 }]);
}

#[test]
fn files_are_renamed_as_shown_and_put_back() {
    let mut window = open(vec2(1120.0, 700.0), |_| {});
    let folder = window.app.data.join("photos");
    std::fs::create_dir_all(&folder).unwrap();
    let names = ["IMG_0001.jpg", "IMG_0002.jpg", "notes.txt"];
    let files: Vec<PathBuf> = names.iter().map(|name| folder.join(name)).collect();
    files.iter().for_each(|file| std::fs::write(file, b"x").unwrap());
    window.click(Role::Tab, "Rename");
    lock(&window.app.made_up).picked = files.clone();
    window.click(Role::Button, "Choose files\u{2026}");
    window.until("the files", |w| w.view.query_by_label_contains("notes.txt").is_some());
    for (field, text) in [("Find", "IMG_"), ("Replace with", "Lake ")] {
        window.view.get_by_role_and_label(Role::TextInput, field).focus();
        window.view.run();
        window.view.event(egui::Event::Text(text.to_owned()));
        window.view.run();
    }
    window.until("the new names", |w| w.view.query_by_label("IMG_0001.jpg: Lake 0001.jpg").is_some());
    window.shot("page-tools-rename");
    window.click(Role::Button, "Rename");
    window.until("the rename", |w| w.has(Role::Button, "Undo the last rename"));
    assert!(folder.join("Lake 0002.jpg").exists() && folder.join("notes.txt").exists() && !files[0].exists());
    window.click(Role::Button, "Undo the last rename");
    window.until("the undo", |_| files.iter().all(|file| file.exists()));
}

#[test]
fn file_safety_and_remote_help_show_what_there_is() {
    for (width, name) in [(1120.0, ""), (460.0, "-narrow")] {
        let mut window = open(vec2(width, 900.0), |app| {
            app.use_security(Security::start(&app.data, true, app.refresher(), Arc::new(|_| {})));
        });
        window.shot(&format!("page-tools-shortcuts{name}"));
        window.click(Role::Tab, "File safety");
        window.until("the quarantine", |w| w.view.query_by_label("Nothing is in quarantine.").is_some());
        window.shot(&format!("page-tools-safety{name}"));
        window.click(Role::Tab, "Remote help");
        window.until("RustDesk", |w| w.view.query_by_label_contains("Looking for RustDesk").is_none());
        window.shot(&format!("page-tools-remote{name}"));
        window.click(Role::Tab, "Startup apps");
    }
}

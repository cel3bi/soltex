//! Vigil's page on a data folder of its own. Nothing here locks, plays, records or asks this PC anything.

use std::time::Duration;

use egui::accesskit::Role;
use egui::{Key, Vec2, vec2};
use egui_kittest::kittest::Queryable;
use soltex_vigil::config::{AlarmScreens, Credential, ExpiryAction, MonitorMode, MonitorSetting, TriggerAction};
use soltex_vigil::{Area, Home, PinCheck, SettingsSession, VigilConfig, Voice};

use crate::hub::lock;
use crate::settings::Destination;
use crate::shell_tests::{Window, still, window};
use crate::vigil::{Facts, Screen};

const PIN: &str = "482913";

fn screen(id: &str, name: &str, x: i32, (width, height): (i32, i32), main: bool) -> Screen {
    Screen { id: id.to_owned(), name: name.to_owned(), area: Area { x, y: 0, width, height }, main }
}

fn facts() -> Facts {
    let screens = vec![
        screen("left", "DELL U2720Q", -1440, (1440, 2560), false),
        screen("middle", "ROG PG279", 0, (2560, 1440), true),
        screen("right", "LG TV", 2560, (1920, 1080), false),
    ];
    Facts { screens, battery: true, ..Facts::default() }
}

/// The page with these settings, and `pin` as the PIN if there is one.
fn open(size: Vec2, pin: Option<&str>, settings: impl FnOnce(&mut VigilConfig)) -> (Window, Home) {
    let mut home = None;
    let window = window(size, still(), Some(Destination::Vigil), |app| {
        let mut made_up = lock(&app.made_up);
        made_up.vigil.facts = facts();
        made_up.vigil.cameras = vec!["Logitech BRIO".to_owned()];
        made_up.vigil.voices = vec![Voice { id: "zira".to_owned(), name: "Zira (English, United States)".to_owned() }];
        drop(made_up);
        let folder = app.vigil_home().unwrap().clone();
        assert!(folder.is_test());
        let mut session = SettingsSession::open(&folder);
        if let Some(pin) = pin {
            session.change_secret(Credential::Pin, pin, None).unwrap();
        }
        session.change(settings).unwrap();
        home = Some(folder);
    });
    (window, home.unwrap())
}

fn type_in(window: &mut Window, field: &str, text: &str) {
    window.view.get_by_role_and_label(Role::PasswordInput, field).focus();
    window.view.run();
    window.view.event(egui::Event::Text(text.to_owned()));
    window.view.run();
}

fn enter(window: &mut Window) {
    type_in(window, "Enter your PIN", PIN);
    window.keys(&[Key::Enter]);
    window.until("the settings to open", |window| window.has(Role::Tab, "Screens"));
}

/// Lets a change settle, and be saved.
fn settle(window: &mut Window) {
    std::thread::sleep(Duration::from_millis(450));
    window.view.run();
}

#[test]
fn setting_it_up_takes_a_pin_typed_twice() {
    let (mut window, home) = open(vec2(1120.0, 780.0), None, |_| {});
    assert!(!window.has(Role::Button, "Lock now"));
    window.shot("page-vigil-setup");
    type_in(&mut window, "New PIN", "123456");
    window.click(Role::Button, "Set up Vigil");
    assert!(window.view.query_by_label_contains("Don't use digits in a row").is_some());
    window.view.get_by_role_and_label(Role::PasswordInput, "New PIN").focus();
    window.view.run();
    for _ in 0..6 {
        window.keys(&[Key::Backspace]);
    }
    type_in(&mut window, "New PIN", PIN);
    type_in(&mut window, "The same again", "482914");
    window.keys(&[Key::Enter]);
    assert!(window.view.query_by_label_contains("The two don't match.").is_some());
    assert!(!home.load().has_pin());
    type_in(&mut window, "The same again", PIN);
    window.keys(&[Key::Enter]);
    window.until("it to be set up", |window| window.has(Role::Tab, "Alarm"));
    let saved = home.load();
    assert!(saved.onboarded && saved.check_pin(&home, PIN) == PinCheck::Correct);
    assert!(window.has(Role::Button, "Lock now"));
    window.shot("page-vigil-lock");
}

#[test]
fn the_settings_need_the_pin() {
    let (mut window, home) = open(vec2(1120.0, 780.0), Some(PIN), |_| {});
    assert!(window.has(Role::Button, "Lock now") && !window.has(Role::Tab, "Alarm"));
    window.shot("page-vigil-gate");
    type_in(&mut window, "Enter your PIN", "111222");
    window.click(Role::Button, "Open Vigil's settings");
    window.until("the answer", |window| window.view.query_by_label_contains("Wrong PIN.").is_some());
    assert!(!window.has(Role::Tab, "Alarm"));
    enter(&mut window);
    assert!(home.load().has_pin());

    // It stays open while the window is.
    window.click(Role::Tab, "Settings");
    window.click(Role::Tab, "Vigil");
    assert!(window.has(Role::Tab, "Alarm"));
}

#[test]
fn a_change_is_saved_once_it_settles() {
    let (mut window, home) = open(vec2(1120.0, 1500.0), Some(PIN), |config| config.expiry = ExpiryAction::ShutDown);
    enter(&mut window);
    assert!(window.view.query_by_label_contains("Apps close without saving.").is_some());
    window.click(Role::Switch, "Hide what's typed");
    window.view.get_by_role_and_label(Role::ComboBox, "Something is plugged in to USB").focus();
    window.view.run();
    window.keys(&[Key::ArrowDown, Key::ArrowDown]);
    settle(&mut window);
    let saved = home.load();
    assert_eq!((saved.hide_typing, saved.on_usb, saved.has_pin()), (true, TriggerAction::Alarm, true));

    // One that hasn't settled is saved when the page closes.
    window.click(Role::Switch, "Keep the PC awake");
    window.click(Role::Tab, "Settings");
    assert!(!home.load().keep_awake);
}

#[test]
fn keys_that_lock_are_pressed_not_typed() {
    let (mut window, home) = open(vec2(1120.0, 780.0), Some(PIN), |_| {});
    enter(&mut window);
    window.click(Role::Button, "Change the keys that lock");
    window.keys(&[Key::K]);
    assert!(window.view.query_by_label_contains("Use at least two of Ctrl, Alt and Shift.").is_some());
    window.view.key_press_modifiers(egui::Modifiers { ctrl: true, shift: true, ..Default::default() }, Key::F9);
    window.view.run();
    settle(&mut window);
    assert_eq!(home.load().hotkey, "Ctrl+Shift+F9");
}

#[test]
fn a_second_pin_and_a_new_one() {
    let (mut window, home) = open(vec2(1120.0, 1500.0), Some(PIN), |_| {});
    enter(&mut window);
    window.click(Role::Button, "Add a second one");
    type_in(&mut window, "New PIN", "739105");
    type_in(&mut window, "The same again", "739105");
    window.shot("page-vigil-second");
    window.keys(&[Key::Enter]);
    window.until("the second one", |window| window.has(Role::Button, "Remove the second one"));
    assert!(home.load().second_pin.is_some());

    window.click(Role::Button, "Change what unlocks it");
    type_in(&mut window, "New PIN", "950284");
    type_in(&mut window, "The same again", "950284");
    window.keys(&[Key::Enter]);
    window.until("the new one", |window| !window.has(Role::PasswordInput, "New PIN"));
    let saved = home.load();
    assert_eq!((saved.check_pin(&home, "950284"), saved.check_pin(&home, PIN)), (PinCheck::Correct, PinCheck::Wrong));
}

#[test]
fn search_finds_its_settings_behind_the_pin() {
    let (mut window, _) = open(vec2(1120.0, 780.0), Some(PIN), |_| {});
    window.click(Role::Tab, "Settings");
    window.view.key_press_modifiers(egui::Modifiers::COMMAND, Key::K);
    window.view.run();
    window.view.event(egui::Event::Text("lock screen bigger letters".to_owned()));
    window.view.run();
    window.keys(&[Key::Enter]);
    assert_eq!(window.view.state().open_page(), Destination::Vigil);
    enter(&mut window);
    let row = window.view.get_by_role_and_label(Role::Slider, "Text size on the lock screen").rect();
    assert!(row.top() > 0.0 && row.bottom() < 780.0, "{row:?}");
}

#[test]
fn monitors_are_set_one_at_a_time() {
    let (mut window, home) = open(vec2(1120.0, 1000.0), Some(PIN), |config| {
        config.monitors = vec![MonitorSetting { id: "right".into(), name: "LG TV".into(), mode: MonitorMode::Clock }];
        config.alarm_screens = AlarmScreens::Chosen;
    });
    enter(&mut window);
    window.click(Role::Tab, "Screens");
    window.shot("page-vigil-screens");
    window.click(Role::RadioButton, "Monitor 1, DELL U2720Q: Black");
    window.view.get_by_role_and_label(Role::ComboBox, "What DELL U2720Q does").focus();
    window.view.run();
    window.keys(&[Key::ArrowDown]);
    let saved = home.load();
    assert_eq!((saved.monitor_mode("left"), saved.monitor_mode("right")), (MonitorMode::PowerOff, MonitorMode::Clock));
    window.click(Role::Button, "Unlock on this one");
    settle(&mut window);
    assert_eq!(home.load().prompt_monitor.as_deref(), Some("left"));
    assert!(window.has(Role::RadioButton, "Monitor 1, DELL U2720Q: You unlock here"));

    window.click(Role::Tab, "Alarm");
    window.click(Role::CheckBox, "3  LG TV");
    settle(&mut window);
    assert_eq!(home.load().alarm_monitors, ["right"]);
}

#[test]
#[ignore = "takes a picture for the README"]
fn the_vigil_picture() {
    let (mut window, _) = open(vec2(1120.0, 1180.0), Some(PIN), |config| config.camera_on = true);
    lock(&window.app.made_up).vigil.posing = true;
    enter(&mut window);
    window.click(Role::Tab, "Screens");
    // The preview is drawn on another thread.
    std::thread::sleep(Duration::from_millis(1500));
    window.view.run();
    window.picture("vigil", vec2(1120.0, 1180.0));
}

#[test]
fn every_tab_draws_at_every_size() {
    for (name, size) in [("", vec2(1120.0, 1900.0)), ("-narrow", vec2(460.0, 1900.0))] {
        let (mut window, _) = open(size, Some(PIN), |config| {
            config.camera_on = true;
            config.set_alert_url(Some("https://discord.com/api/webhooks/123/abc")).unwrap();
        });
        enter(&mut window);
        for tab in ["Lock", "Alarm", "Alerts", "Camera", "Screens"] {
            window.click(Role::Tab, tab);
            if tab == "Alarm" {
                window.click(Role::Button, "Open More about how it looks");
                window.click(Role::Button, "Open Pick each sound yourself");
            }
            // The previews are drawn on another thread.
            if std::env::var_os("SOLTEX_SHOTS").is_some() {
                std::thread::sleep(Duration::from_millis(900));
                window.view.run();
            }
            window.shot(&format!("page-vigil-{}{name}", tab.to_lowercase()));
        }
    }
}

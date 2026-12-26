//! The whole window, drawn off screen. Set SOLTEX_SHOTS to a folder to look at the pictures, and add
//! `-- --test-threads=1`: Windows' software renderer crashes when several tests draw with it at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use egui::accesskit::Role;
use egui::{Key, Modifiers, Vec2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use soltex_ui::{Look, Mode, Tone};

use crate::app::App;
use crate::hub::Hub;
use crate::settings::{Destination, HIDDEN_PAGES, SCALE, THEME, ThemePreference};
use crate::shell::{FOOTER, Shell, main_pages};

struct Folder(std::path::PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Self(std::env::temp_dir().join(format!("soltex-shell-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A window on its own settings, and those settings. The folder goes last.
pub struct Window {
    pub view: Harness<'static, Shell>,
    pub app: Arc<App>,
    _folder: Folder,
}

pub fn window(size: Vec2, look: Look, page: Option<Destination>, prepare: impl FnOnce(&App)) -> Window {
    let folder = Folder::new();
    let app = Arc::new(App::new(Arc::new(Hub::new().unwrap()), folder.0.clone(), true));
    prepare(&app);
    let shell = Shell::new(Arc::clone(&app), page);
    let mut ready = false;
    let draw = move |ui: &mut egui::Ui, shell: &mut Shell| {
        if !ready {
            soltex_ui::fonts::install(ui.ctx());
            soltex_ui::apply(ui.ctx(), look);
            ready = true;
            ui.ctx().request_repaint();
            return;
        }
        shell.ui(ui);
    };
    let mut builder = Harness::builder().with_size(size).with_max_steps(200);
    // Drawing pixels is slow, and only pictures need it.
    if std::env::var_os("SOLTEX_SHOTS").is_some() {
        builder = builder.wgpu();
    }
    let mut view = builder.build_ui_state(draw, shell);
    view.run();
    Window { view, app, _folder: folder }
}

pub fn still() -> Look {
    Look { motion: false, ..Look::default() }
}

impl Window {
    pub fn shot(&mut self, name: &str) {
        if let Some(folder) = std::env::var_os("SOLTEX_SHOTS") {
            std::fs::create_dir_all(&folder).unwrap();
            self.view.render().unwrap().save(std::path::Path::new(&folder).join(format!("{name}.png"))).unwrap();
        }
    }
    /// A sharp one for the README, without the pointer and the test window's edge.
    pub fn picture(&mut self, name: &str, size: Vec2) {
        const SHARP: f32 = 1.5;
        const EDGE: u32 = (8.0 * SHARP) as u32;
        let folder = std::env::var_os("SOLTEX_SHOTS").expect("SOLTEX_SHOTS says where pictures go");
        std::fs::create_dir_all(&folder).unwrap();
        self.view.remove_cursor();
        self.view.set_pixels_per_point(SHARP);
        self.view.run();
        self.view.set_size(size);
        self.view.run();
        let whole = self.view.render().unwrap();
        let (width, height) = (whole.width() - 2 * EDGE, whole.height() - 2 * EDGE);
        let inside = image::imageops::crop_imm(&whole, EDGE, EDGE, width, height).to_image();
        inside.save(std::path::Path::new(&folder).join(format!("{name}.png"))).unwrap();
    }
    pub fn keys(&mut self, keys: &[Key]) {
        for key in keys {
            self.view.key_press(*key);
            self.view.run();
        }
    }
    fn search(&mut self, text: &str) {
        self.view.key_press_modifiers(Modifiers::COMMAND, Key::K);
        self.view.run();
        self.view.event(egui::Event::Text(text.to_owned()));
        self.view.run();
    }
}

#[test]
fn every_page_draws_at_every_size() {
    let pages: Vec<_> = main_pages().chain(&FOOTER).collect();
    for item in pages {
        let mut wide = window(vec2(1120.0, 780.0), still(), Some(item.page), |_| {});
        wide.shot(&format!("app-{:?}", item.page));
        let mut narrow = window(vec2(460.0, 420.0), still(), Some(item.page), |_| {});
        narrow.shot(&format!("app-{:?}-narrow", item.page));
    }
    let mut light = window(vec2(1120.0, 780.0), Look { mode: Mode::Light, ..still() }, Some(Destination::Settings), |_| {});
    light.shot("app-Settings-light");
    let mut large = window(vec2(1120.0, 780.0), Look { zoom: 2.0, ..still() }, Some(Destination::Settings), |_| {});
    large.shot("app-Settings-200");
}

#[test]
fn navigation_opens_pages_and_hidden_ones_stay_out() {
    let mut window = window(vec2(1120.0, 780.0), still(), None, |app| app.set(&HIDDEN_PAGES, vec![Destination::Tools]));
    assert!(window.view.query_by_role_and_label(Role::Tab, "Tools").is_none());
    window.view.get_by_role_and_label(Role::Tab, "Settings").click();
    window.view.run();
    assert_eq!(window.view.state().open_page(), Destination::Settings);

    // Opened another way, a hidden page is listed while it is open.
    window.search("tools");
    window.keys(&[Key::Enter]);
    assert_eq!(window.view.state().open_page(), Destination::Tools);
    assert!(window.view.query_by_role_and_label(Role::Tab, "Tools").is_some());
}

#[test]
fn search_opens_the_row_from_the_keyboard() {
    let mut window = window(vec2(1120.0, 500.0), still(), None, |_| {});
    window.search("start with login");
    window.shot("app-search");
    assert_eq!(window.view.state().open_page(), Destination::MyPc);
    window.search("start at sign in");
    window.keys(&[Key::Enter]);
    assert_eq!(window.view.state().open_page(), Destination::Settings);
    let row = window.view.get_by_role_and_label(Role::Switch, "Start when I sign in to Windows").rect();
    assert!(row.top() > 0.0 && row.bottom() < 500.0, "the row is on screen: {row:?}");

    window.search("audio");
    window.keys(&[Key::Escape]);
    assert_eq!(window.view.state().open_page(), Destination::Settings);
}

#[test]
fn settings_are_saved_as_they_change() {
    let mut window = window(vec2(1120.0, 780.0), still(), Some(Destination::Settings), |_| {});
    window.view.get_by_label("Theme: Light").click();
    window.view.run();
    assert_eq!(window.app.settings.get(&THEME), ThemePreference::Light);
    window.view.get_by_role_and_label(Role::Slider, "Text and control size").focus();
    window.view.run();
    window.keys(&[Key::ArrowRight, Key::ArrowRight]);
    assert_eq!(window.app.settings.get(&SCALE), 110);
}

#[test]
fn a_message_goes_once_its_button_is_pressed() {
    let mut window = window(vec2(1120.0, 780.0), still(), None, |app| {
        let run: crate::app::Action = Arc::new(|app: &Arc<App>| app.show(Tone::Good, "Test", "Done."));
        app.offer(Tone::Warn, "Test", "Two settings changed.", Some(("Put back", run)));
    });
    window.shot("app-message");
    window.view.get_by_role_and_label(Role::Button, "Put back").click();
    window.view.run();
    assert_eq!(window.app.banner().unwrap().text, "Done.");
    window.view.get_by_role_and_label(Role::Button, "Close message").click();
    window.view.run();
    assert!(window.app.banner().is_none());
    assert_eq!(window.app.events().len(), 2);
}

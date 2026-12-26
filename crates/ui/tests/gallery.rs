//! Draws the controls the way pages use them. Set SOLTEX_SHOTS to a folder to look at the pictures.

use egui::{Color32, Frame, Margin, Panel, Vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use soltex_ui::*;

#[derive(Clone)]
struct State {
    page: usize,
    look: usize,
    color: Option<usize>,
    opacity: f32,
    line: bool,
    maximized: bool,
    open: bool,
    align: u8,
    combine: u8,
    text: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            page: 1,
            look: 3,
            color: Some(0),
            opacity: 40.0,
            line: false,
            maximized: true,
            open: true,
            align: 1,
            combine: 0,
            text: String::new(),
        }
    }
}

const NAV: [(&str, &str); 9] = [
    (icon::HOME, "Home"),
    (icon::TASKBAR, "Taskbar"),
    (icon::START, "Start"),
    (icon::FOLDER, "File Explorer"),
    (icon::APPEARANCE, "Appearance"),
    (icon::PRIVACY, "Privacy"),
    (icon::AUDIO, "Audio"),
    (icon::COOLING, "Cooling"),
    (icon::LOCK, "Vigil"),
];

fn sample(ui: &mut egui::Ui, state: &mut State) {
    let p = Palette::of(ui);
    let compact = ui.available_width() < 820.0;
    Panel::left("nav")
        .exact_size(if compact { 60.0 } else { 220.0 })
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(p.rail).inner_margin(Margin::symmetric(10, 14)))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (index, (glyph, label)) in NAV.iter().enumerate() {
                if nav_item(ui, glyph, label, state.page == index, compact).clicked() {
                    state.page = index;
                }
            }
        });
    egui::CentralPanel::no_frame().frame(Frame::new().fill(p.canvas)).show(ui, |ui| {
        page(
            ui,
            "Taskbar",
            false,
            |ui| {
                link(ui, "Windows settings");
            },
            |ui| {
                notice(ui, Tone::Warn, "Windows changed 2 settings back.", |ui| {
                    Button::new("Put back").show(ui);
                });
                section(ui, "Look", "Inspired by TranslucentTB");
                let names = ["Windows default", "Opaque", "Clear", "Acrylic", "Blur"];
                expander(
                    ui,
                    "Desktop",
                    "Acrylic, 40%, no line",
                    &mut state.open,
                    |_| {},
                    |ui| {
                        Row::new("Style").show(ui, |ui| {
                            let choices: Vec<(usize, String)> = names.iter().enumerate().map(|(i, n)| (i, (*n).to_owned())).collect();
                            select(ui, "Style", &mut state.look, &choices, 180.0);
                        });
                        Row::new("Color").show(ui, |ui| {
                            let colors = [
                                (Color32::BLACK, "Black"),
                                (Color32::from_rgb(0x20, 0x20, 0x20), "Graphite"),
                                (Color32::WHITE, "White"),
                                (Color32::from_rgb(0, 0x67, 0xC0), "Blue"),
                                (Color32::from_rgb(0x74, 0x4D, 0xA9), "Purple"),
                                (Color32::from_rgb(0xC3, 0x23, 0x5B), "Rose"),
                                (Color32::from_rgb(0x10, 0x7C, 0x41), "Green"),
                            ];
                            swatches(ui, "Color", &mut state.color, &colors);
                        });
                        Row::new("Opacity").show(ui, |ui| {
                            Slider::new("Opacity", 0.0..=100.0).reading(|v| format!("{v:.0}%")).show(ui, &mut state.opacity);
                        });
                        Row::new("Line above the taskbar").last().switch(ui, &mut state.line);
                    },
                );
                Row::new("Window maximized").hint("Opaque, no line").switch(ui, &mut state.maximized);
                soltex_ui::checkbox(ui, &mut state.maximized, "Follow each display");
                soltex_ui::checkbox(ui, &mut state.line, "Keep the line while the battery saver is on");
                Row::new("Battery saver").hint("Opaque").switch(ui, &mut state.line);
                section(ui, "Behavior", "");
                Row::new("Alignment").show(ui, |ui| segmented(ui, "Alignment", &mut state.align, &[(0, "Left"), (1, "Center")]));
                Row::new("Combine buttons")
                    .hint("Group the windows of an app into one button.")
                    .status(p.good, "Changed. Undo is in History.")
                    .show(ui, |ui| segmented(ui, "Combine buttons", &mut state.combine, &[(0, "Always"), (1, "When full"), (2, "Never")]));
                Row::new("Note").show(ui, |ui| text_field(ui, "Note", &mut state.text, "Back at 3", 240.0));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    Button::new("Apply").primary().show(ui);
                    Button::new("Restart Explorer").icon(icon::REFRESH).show(ui);
                    Button::new("Remove").danger().show(ui);
                    Button::new("Reset").quiet().show(ui);
                    Button::new("Apply").primary().enabled(false).show(ui);
                });
                ui.add_space(14.0);
                meter(ui, 0.62, 0.8, Vec2::new(260.0, 6.0));
            },
        );
    });
}

/// Drawing pixels is slow, and only pictures need it.
fn builder<T>() -> egui_kittest::HarnessBuilder<T> {
    let builder = Harness::builder();
    if std::env::var_os("SOLTEX_SHOTS").is_some() { builder.wgpu() } else { builder }
}

fn harness(size: Vec2, scale: f32, look: Look) -> Harness<'static, State> {
    let mut ready = false;
    let mut harness = builder().with_size(size).with_pixels_per_point(scale).build_ui_state(
        move |ui, state| {
            if !ready {
                fonts::install(ui.ctx());
                apply(ui.ctx(), look);
                ready = true;
                ui.ctx().request_repaint();
                return;
            }
            sample(ui, state);
        },
        State::default(),
    );
    harness.run();
    harness
}

fn save(harness: &mut Harness<'static, State>, name: &str) {
    if let Some(folder) = std::env::var_os("SOLTEX_SHOTS") {
        std::fs::create_dir_all(&folder).unwrap();
        harness.render().unwrap().save(std::path::Path::new(&folder).join(format!("{name}.png"))).unwrap();
    }
}

#[test]
fn draws_in_every_mode_and_size() {
    for (name, mode, accent) in
        [("dark", Mode::Dark, Accent::Coral), ("light", Mode::Light, Accent::Coral), ("contrast", Mode::HighContrast, Accent::Coral)]
    {
        let mut harness = harness(Vec2::new(1120.0, 820.0), 1.0, Look { mode, accent, ..Look::default() });
        save(&mut harness, name);
    }
    let mut narrow = harness(Vec2::new(480.0, 820.0), 1.0, Look::default());
    save(&mut narrow, "narrow");
    let mut sharp = harness(Vec2::new(1120.0, 820.0), 1.5, Look::default());
    save(&mut sharp, "dark-150");
}

#[test]
fn works_from_the_keyboard_and_reads_out() {
    let mut harness = harness(Vec2::new(1120.0, 1100.0), 1.0, Look { motion: false, ..Look::default() });
    let before = harness.state().maximized;
    harness.get_by_role_and_label(egui::accesskit::Role::Switch, "Window maximized").focus();
    harness.run();
    harness.key_press(egui::Key::Space);
    harness.run();
    assert_ne!(harness.state().maximized, before);

    harness.get_by_role_and_label(egui::accesskit::Role::Slider, "Opacity").focus();
    harness.run();
    harness.key_press(egui::Key::ArrowRight);
    harness.run();
    assert_eq!(harness.state().opacity, 41.0);

    harness.get_by_label("Alignment: Center").focus();
    harness.run();
    harness.key_press(egui::Key::ArrowLeft);
    harness.run();
    assert_eq!(harness.state().align, 0);

    // The arrows change the choice and stay on it.
    for (role, name, keys) in [
        (egui::accesskit::Role::RadioButton, "Combine buttons: Always", [egui::Key::ArrowRight, egui::Key::ArrowRight]),
        (egui::accesskit::Role::ComboBox, "Style", [egui::Key::ArrowUp, egui::Key::ArrowUp]),
    ] {
        harness.get_by_role_and_label(role, name).focus();
        harness.run();
        for key in keys {
            harness.key_press(key);
            harness.run();
        }
    }
    assert_eq!((harness.state().combine, harness.state().look), (2, 1));

    harness.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Style").click();
    harness.run();
    harness.get_by_label("Clear").click();
    harness.run();
    assert_eq!(harness.state().look, 2);
}

#[derive(Clone)]
struct Curves {
    bands: Vec<EqPoint>,
    band: usize,
    fan: Vec<FanPoint>,
    point: usize,
    saves: u32,
}

const LIMITS: FanLimits = FanLimits { lowest: 20, highest: 60, full_speed: 50, minimum: 25, most_points: 8 };

fn curves(look: Look) -> Harness<'static, Curves> {
    let bands = [60.0, 170.0, 310.0, 600.0, 1000.0, 3000.0, 6000.0, 9000.0, 12_000.0, 16_000.0];
    let start = Curves {
        bands: bands
            .iter()
            .map(|hz| EqPoint { hz: *hz, db: Some(if *hz > 5000.0 { 3.0 } else { 0.0 }), q: EQ_FLAT_WIDTH, on: *hz != 600.0 })
            .collect(),
        band: 4,
        fan: [(22, 28), (30, 40), (38, 62), (50, 100)].map(|(temperature, duty)| FanPoint { temperature, duty }).to_vec(),
        point: 1,
        saves: 0,
    };
    let mut ready = false;
    let mut harness = builder().with_size(Vec2::new(900.0, 700.0)).build_ui_state(
        move |ui, state: &mut Curves| {
            if !ready {
                fonts::install(ui.ctx());
                apply(ui.ctx(), look);
                ready = true;
                ui.ctx().request_repaint();
                return;
            }
            let p = Palette::of(ui);
            Frame::new().fill(p.canvas).inner_margin(Margin::same(24)).show(ui, |ui| {
                panel(ui, |ui| {
                    let total: Vec<(f32, f32)> = (0..=200)
                        .map(|step| 20.0 * 1000_f32.powf(step as f32 / 200.0))
                        .map(|hz| (hz, 3.0 * (hz / 900.0).ln().sin()))
                        .collect();
                    let edited = eq_editor(ui, "Equalizer", &mut state.bands, &mut state.band, &total, &[]);
                    state.saves += u32::from(edited.finished);
                });
                ui.add_space(16.0);
                panel(ui, |ui| {
                    let edited = fan_editor(ui, "Radiator fans", &mut state.fan, &mut state.point, LIMITS, Some(33.4));
                    state.saves += u32::from(edited.finished);
                });
                ui.add_space(16.0);
                history(ui, "Processor", (0..40).map(|step| 40.0 + 30.0 * (step as f32 / 5.0).sin()), 60, 100.0, Vec2::new(300.0, 48.0));
            });
        },
        start,
    );
    harness.run();
    harness
}

#[test]
fn curves_draw_and_move_from_the_keyboard() {
    for (name, mode) in [("curves", Mode::Dark), ("curves-light", Mode::Light)] {
        let mut harness = curves(Look { mode, motion: false, ..Look::default() });
        if let Some(folder) = std::env::var_os("SOLTEX_SHOTS") {
            harness.render().unwrap().save(std::path::Path::new(&folder).join(format!("{name}.png"))).unwrap();
        }
    }
    let mut harness = curves(Look { motion: false, ..Look::default() });
    harness.get_by_label("Equalizer").focus();
    harness.run();
    for key in [egui::Key::Num7, egui::Key::ArrowUp, egui::Key::ArrowUp, egui::Key::ArrowRight, egui::Key::Space] {
        harness.key_press(key);
        harness.run();
    }
    let state = harness.state();
    assert_eq!((state.band, state.bands[6].db, state.bands[6].hz, state.bands[6].on), (6, Some(4.0), 6360.0, false));
    assert_eq!(state.saves, 4);

    harness.get_by_label("Radiator fans").focus();
    harness.run();
    for key in [egui::Key::Num2, egui::Key::ArrowUp, egui::Key::ArrowLeft, egui::Key::Insert] {
        harness.key_press(key);
        harness.run();
    }
    let state = harness.state();
    assert_eq!(state.fan[1], FanPoint { temperature: 29, duty: 41 });
    assert_eq!((state.fan.len(), state.point, state.saves), (5, 2, 7));
}

#[test]
fn curves_follow_the_mouse() {
    let mut harness = curves(Look { motion: false, ..Look::default() });
    let area = harness.get_by_label("Equalizer").rect();
    // Band 5 is at 1 kHz and 0 dB: the middle of the scale, a little right of the middle across.
    let plot = egui::Rect::from_min_max(area.min + Vec2::new(38.0, 10.0), area.max - Vec2::new(12.0, 22.0));
    let start = egui::pos2(plot.left() + plot.width() * (50_f32.ln() / 1000_f32.ln()), plot.center().y);
    let button = |pressed| egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    harness.event(egui::Event::PointerMoved(start));
    harness.event(button(true));
    harness.run();
    assert_eq!(harness.state().bands[4].db, Some(0.0), "a press alone moves nothing");
    for step in 1..=4 {
        harness.event(egui::Event::PointerMoved(start - Vec2::new(0.0, plot.height() / 12.0 * step as f32)));
        harness.run();
    }
    assert_eq!(harness.state().saves, 0, "nothing is saved while dragging");
    harness.event(button(false));
    harness.run();
    let state = harness.state();
    assert_eq!((state.bands[4].hz, state.bands[4].db, state.saves), (1000.0, Some(12.0), 1));
}

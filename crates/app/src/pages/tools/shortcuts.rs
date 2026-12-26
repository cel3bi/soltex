//! What works in every app: keep awake, always on top, picking a color, copying text from the screen, window zones and
//! remapped keys.

use std::sync::Arc;

use egui::{Color32, Rect, Ui, pos2, vec2};
use soltex_tools::keys::KEYS;
use soltex_tools::{Area, KeyRemap, ToolsSettings, WindowZonesLayout, zones};
use soltex_ui::{Button, Palette, Row, Tone, fonts, icon, icon_button, section, select, switch, tiles};

use crate::app::App;
use crate::search::Entry;
use crate::settings::Destination;

const AWAKE: &str = "Keep awake";
const ON_TOP: &str = "Always on top";
const COLOR: &str = "Color picker";
const TEXT: &str = "Text extractor";
const ZONES: &str = "Window zones";
const KEYS_ROW: &str = "Key remapping";
pub const ANCHORS: [&str; 6] = [AWAKE, ON_TOP, COLOR, TEXT, ZONES, KEYS_ROW];

/// What "Acts as" can say besides a key.
const CHOOSE: &str = "Choose a key";
const TURNED_OFF: &str = "Turned off";
const LIST: f32 = 150.0;

pub fn ui(ui: &mut Ui, app: &Arc<App>) {
    let p = Palette::of(ui);
    let saved = app.tools_settings();
    let mut next = saved.clone();
    let now = app.tools_snapshot();

    let mut awake = now.awake;
    let row = Row::new(AWAKE).hint("The PC and its screens stay on until you turn this off or quit Soltex.");
    if row.status(p.warn, now.keep_awake.unwrap_or_default()).switch(ui, &mut awake)
        && let Some(tools) = app.tools()
    {
        tools.set_keep_awake(awake);
    }

    section(ui, "Shortcuts", "Inspired by PowerToys");
    shortcut(
        ui,
        ON_TOP,
        "Win+Ctrl+T",
        "keeps the window you are using above the others.",
        now.always_on_top,
        &mut next.always_on_top,
        None,
    );
    let pick = || _ = app.tools().map(|tools| tools.pick_color());
    let about = "copies the color of any point on the screen.";
    shortcut(ui, COLOR, "Win+Shift+C", about, now.color_picker, &mut next.color_picker, Some(("Pick a color", &pick)));
    let read = || _ = app.tools().map(|tools| tools.extract_text());
    let about = "copies the text in any part of the screen, even in a picture.";
    shortcut(ui, TEXT, "Win+Shift+T", about, now.text_extractor, &mut next.text_extractor, Some(("Copy text", &read)));

    section(ui, ZONES, "Inspired by FancyZones");
    ui.add_space(6.0);
    let layouts = WindowZonesLayout::ALL.map(|layout| (layout, layout.label()));
    tiles(ui, ZONES, &mut next.zones, &layouts, vec2(108.0, 66.0), picture);
    ui.add_space(10.0);
    let on = next.zones != WindowZonesLayout::Off;
    soltex_ui::hint(
        ui,
        if on { "Hold Shift while you drag a window, then drop it in a zone." } else { "Pick a layout to drop windows into with Shift." },
    );
    if let Some(problem) = now.zones {
        soltex_ui::notice(ui, Tone::Warn, problem, |_| {});
    }

    remaps(ui, app, &mut next, now.remaps);
    if next != saved {
        app.set_tools(next);
    }
}

type Now<'a> = Option<(&'a str, &'a dyn Fn())>;

fn shortcut(ui: &mut Ui, title: &str, keys: &str, does: &str, problem: Option<&str>, on: &mut bool, now: Now<'_>) {
    let p = Palette::of(ui);
    let about = format!("{keys} {does}");
    Row::new(title).hint(&about).status(p.warn, problem.unwrap_or_default()).show(ui, |ui| {
        switch(ui, on, title);
        if let Some((text, run)) = now {
            ui.add_space(6.0);
            if Button::new(text).show(ui).clicked() {
                run();
            }
        }
    });
}

/// The zones of a layout, as small as the tile.
fn picture(painter: &egui::Painter, rect: Rect, layout: WindowZonesLayout, color: Color32) {
    let screen = Area { x: 0, y: 0, width: 1600, height: 900 };
    if layout == WindowZonesLayout::Off {
        painter.text(rect.center(), egui::Align2::CENTER_CENTER, icon::CLOSE, fonts::icons(14.0), color);
        return;
    }
    let scale = vec2(rect.width() / 1600.0, rect.height() / 900.0);
    for zone in zones(layout, screen) {
        let corner = |x: i32, y: i32| pos2(rect.left() + x as f32 * scale.x, rect.top() + y as f32 * scale.y);
        let zone = Rect::from_min_max(corner(zone.x, zone.y), corner(zone.x + zone.width, zone.y + zone.height)).shrink(1.0);
        painter.rect_filled(zone, 2, color.gamma_multiply(0.45));
    }
}

/// The first is the key; then what it does.
fn targets(chosen: bool) -> Vec<(Option<u16>, String)> {
    let unset = (!chosen).then(|| (None, CHOOSE.to_owned()));
    let keys = KEYS.iter().map(|(key, name)| (Some(*key), (*name).to_owned()));
    unset.into_iter().chain([(Some(0), TURNED_OFF.to_owned())]).chain(keys).collect()
}

fn remaps(ui: &mut Ui, app: &Arc<App>, settings: &mut ToolsSettings, problem: Option<&str>) {
    let p = Palette::of(ui);
    section(ui, "Keyboard", "");
    let can_add = settings.remaps.can_add();
    let row = Row::new(KEYS_ROW).hint("Make a key act as another key, or turn it off.").status(p.warn, problem.unwrap_or_default());
    let row = if settings.remaps.is_empty() { row.last() } else { row };
    let add = row.show(ui, |ui| Button::new("Add a key").icon(icon::ADD).enabled(can_add).name("Add a key remap").show(ui).clicked());
    let keys: Vec<(u16, String)> = KEYS.iter().map(|(key, name)| (*key, (*name).to_owned())).collect();
    for (index, remap) in settings.remaps.clone().iter().enumerate() {
        let mut next = remap;
        let mut remove = false;
        ui.push_id(("remap", index), |ui| {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 6.0);
                let name = format!("Key {}", index + 1);
                select(ui, &name, &mut next.from, &keys, LIST);
                ui.label(egui::RichText::new("acts as").color(p.muted));
                let mut target = remap.is_chosen().then_some(remap.to);
                if select(ui, &format!("{name} acts as"), &mut target, &targets(remap.is_chosen()), LIST).changed()
                    && let Some(to) = target
                {
                    next.to = to;
                }
                remove = icon_button(ui, icon::DELETE, &format!("Remove {}", name.to_lowercase())).clicked();
            });
        });
        if remove {
            settings.remaps = settings.remaps.clone().removed(index);
            break;
        }
        // A row whose target isn't chosen yet has the same key twice, and keeps that when its key changes.
        if next.from != remap.from && !remap.is_chosen() {
            next = KeyRemap { from: next.from, to: next.from };
        }
        if next != remap {
            match settings.remaps.clone().changed(index, next) {
                Ok(remaps) => settings.remaps = remaps,
                Err(problem) => app.show(Tone::Warn, KEYS_ROW, problem),
            }
        }
    }
    if add {
        settings.remaps = settings.remaps.clone().added();
    }
}

pub fn entries() -> Vec<Entry> {
    [
        (AWAKE, "caffeine prevent sleep stay on screen off"),
        (ON_TOP, "pin window topmost above win ctrl t"),
        (COLOR, "colour hex rgb eyedropper win shift c"),
        (TEXT, "ocr copy text from picture screenshot win shift t"),
        (ZONES, "fancyzones snap layout grid columns shift drag"),
        (KEYS_ROW, "remap keyboard caps lock disable key keyboard manager"),
    ]
    .map(|(title, words)| Entry::new(Destination::Tools, title, "Tools, Shortcuts", words))
    .into()
}

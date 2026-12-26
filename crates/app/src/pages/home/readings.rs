//! The four readings at the top of Home, and which apps are behind them. Nothing is measured while Home isn't on screen.

use std::sync::Arc;

use egui::{Align2, Sense, Ui, WidgetInfo, accesskit::Role, pos2, vec2};
use soltex_system::{Detail, HISTORY, Process, Readings, Watch, bytes_text, network_line, rate_text};
use soltex_ui::{Palette, expander, fonts, hint, history, reading, used};

use crate::app::App;

pub const BUSIEST: &str = "Busiest apps";
/// Below this width the readings sit two by two.
const FOUR: f32 = 620.0;
const GAP: f32 = 28.0;
const GRAPH: f32 = 34.0;
/// A quiet connection doesn't fill its graph.
const LEAST_RATE: f32 = 100.0 * 1024.0;

#[derive(Default)]
pub struct Performance {
    apps_open: bool,
    watch: Option<(Detail, Option<Watch>)>,
}

impl Performance {
    pub fn stop(&mut self) {
        self.watch = None;
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let detail = if self.apps_open { Detail::Processes } else { Detail::Totals };
        if self.watch.as_ref().is_none_or(|(watched, _)| *watched != detail) {
            // The new one before the old one goes, so the readings never stop in between.
            let watch = app.watch(detail);
            self.watch = Some((detail, watch));
        }
        let now = app.readings();
        ui.add_space(8.0);
        let width = ui.available_width();
        let across = if width >= FOUR { 4 } else { 2 };
        let cell = (width - GAP * (across - 1) as f32) / across as f32;
        for row in 0..4 / across {
            if row > 0 {
                ui.add_space(20.0);
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for index in row * across..(row + 1) * across {
                    ui.vertical(|ui| {
                        ui.set_width(cell);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        one(ui, index, &now, vec2(cell, GRAPH));
                    });
                }
            });
        }
        ui.add_space(14.0);
        let mut open = self.apps_open;
        expander(
            ui,
            BUSIEST,
            "The apps that use the most processor time right now",
            &mut open,
            |_| {},
            |ui| apps(ui, now.processes.as_deref()),
        );
        self.apps_open = open;
    }
}

fn one(ui: &mut Ui, index: usize, now: &Readings, graph: egui::Vec2) {
    let percent = |value: f64| (format!("{value:.0}"), "%");
    // Before the first reading, and when Windows doesn't say.
    let missing = || ("\u{2013}".to_owned(), "");
    let absent = if now.taken.is_some() { "No reading" } else { " " };
    let line = |ui: &mut Ui, name: &str, values: &[f32], highest: f32| {
        history(ui, name, values.iter().copied(), HISTORY, highest, graph);
    };
    match index {
        0 => {
            let (value, unit) = now.cpu.map_or_else(missing, percent);
            reading(ui, &value, unit, "Processor");
            line(ui, "Processor use over the last two minutes", &now.history.cpu, 100.0);
            let peak = now.history.cpu.iter().copied().fold(0.0, f32::max);
            hint(ui, &if now.taken.is_some() { format!("Highest {peak:.0}% in two minutes") } else { " ".to_owned() });
        }
        1 => {
            let (value, unit) = now.memory.map_or_else(missing, |memory| percent(memory.percent()));
            reading(ui, &value, unit, "Memory");
            line(ui, "Memory use over the last two minutes", &now.history.memory, 100.0);
            let detail = now.memory.map(|memory| format!("{} of {}", bytes_text(memory.used), bytes_text(memory.total)));
            hint(ui, detail.as_deref().unwrap_or(absent));
        }
        2 => {
            let storage = now.storage.as_ref();
            let (value, unit) = storage.map_or_else(missing, |storage| percent(storage.percent_used()));
            let name = storage.map_or_else(|| "Storage".to_owned(), |storage| format!("Storage ({})", storage.drive));
            reading(ui, &value, unit, &name);
            used(ui, "Storage in use", storage.map_or(0.0, |storage| storage.percent_used() as f32 / 100.0), graph);
            let detail = storage.map(|storage| format!("{} free of {}", bytes_text(storage.free), bytes_text(storage.total)));
            hint(ui, detail.as_deref().unwrap_or(absent));
        }
        _ => {
            let rate = now.network.map(|network| rate_text(network.download + network.upload));
            let (value, unit) = rate.as_deref().and_then(|rate| rate.split_once([' ', '\u{A0}'])).unwrap_or(("\u{2013}", ""));
            reading(ui, value, unit, "Network");
            let highest = now.history.download.iter().copied().fold(LEAST_RATE, f32::max);
            line(ui, "Download speed over the last two minutes", &now.history.download, highest);
            let missing = if now.taken.is_some() { "No connection" } else { " " };
            hint(ui, now.network.map(network_line).as_deref().unwrap_or(missing));
        }
    }
}

fn apps(ui: &mut Ui, processes: Option<&[Process]>) {
    ui.add_space(8.0);
    match processes {
        None => _ = hint(ui, "Looking\u{2026}"),
        Some([]) => _ = hint(ui, "Windows didn't list any apps."),
        Some(processes) => processes.iter().for_each(|process| line(ui, process)),
    }
    ui.add_space(8.0);
}

fn line(ui: &mut Ui, process: &Process) {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let (cpu, memory) = (format!("{:.1}%", process.cpu), bytes_text(process.memory));
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{}: {cpu} processor, {memory} memory", process.name)));
    let middle = rect.center().y;
    let name = egui::Rect::from_min_max(rect.min, pos2(rect.right() - 176.0, rect.bottom()));
    soltex_ui::clipped_text(ui, name, &process.name, fonts::regular(fonts::BODY), p.text);
    ui.painter().text(pos2(rect.right() - 92.0, middle), Align2::RIGHT_CENTER, cpu, fonts::mono(fonts::SMALL), p.text);
    ui.painter().text(pos2(rect.right(), middle), Align2::RIGHT_CENTER, memory, fonts::mono(fonts::SMALL), p.muted);
}

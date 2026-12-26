//! What this PC is, ready to copy when somebody asks.

use egui::{Label, RichText, Sense, Ui, WidgetInfo, accesskit::Role, pos2, vec2};
use soltex_system::{PcFacts, bytes_text, uptime, uptime_text};
use soltex_ui::{Button, Palette, fonts, icon};

use crate::app::App;

pub const TITLE: &str = "This PC";
const NAMES: f32 = 132.0;

#[derive(Default)]
pub struct Facts {
    known: Option<(String, PcFacts)>,
}

impl Facts {
    /// "Windows 11 Home 25H2 (build 26200.1234)"
    pub fn windows(&mut self, app: &App) -> &str {
        &self.known.get_or_insert_with(|| app.about_pc()).0
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &App) {
        let (windows, pc) = self.known.get_or_insert_with(|| app.about_pc());
        let memory = pc.memory.or(app.readings().memory.map(|memory| memory.total));
        let lines = [
            ("Name", pc.computer.clone()),
            ("Windows", windows.clone()),
            ("Processor", pc.processor.clone()),
            ("Memory", memory.map_or_else(|| "Unknown".to_owned(), bytes_text)),
            ("Running for", uptime_text(uptime())),
            ("Soltex", env!("CARGO_PKG_VERSION").to_owned()),
        ];
        for (name, value) in &lines {
            line(ui, name, value);
        }
        ui.add_space(8.0);
        if Button::new("Copy").quiet().icon(icon::COPY).name("Copy the facts about this PC").show(ui).clicked() {
            // Not the name: this usually ends up in a forum or a bug report.
            let text: Vec<String> = lines.iter().skip(1).map(|(name, value)| format!("{name}: {value}")).collect();
            ui.ctx().copy_text(text.join("\r\n"));
        }
    }
}

fn line(ui: &mut Ui, name: &str, value: &str) {
    let p = Palette::of(ui);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let (rect, response) = ui.allocate_exact_size(vec2(NAMES, 26.0), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{name}: {value}")));
        let at = pos2(rect.left(), rect.top() + 4.0);
        ui.painter().text(at, egui::Align2::LEFT_TOP, name, fonts::regular(fonts::BODY), p.muted);
        ui.vertical(|ui| {
            ui.add_space(4.0);
            ui.add(Label::new(RichText::new(value).color(p.text)).wrap());
        });
    });
}

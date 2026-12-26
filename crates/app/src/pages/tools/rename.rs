//! Renaming many files at once: choose them, say what to find and what to put instead, look at the new names, rename.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Align2, Color32, Rect, ScrollArea, Sense, Ui, WidgetInfo, accesskit::Role, pos2, vec2};
use soltex_tools::{BatchRename, RenameItem, RenameRule};
use soltex_ui::{Button, Palette, checkbox, clipped_text, fonts, hint, icon, inset, text_field};

use crate::app::App;
use crate::dialogs::{Ask, Choose};
use crate::job::Job;

const LINE: f32 = 26.0;
/// Below this width the old and the new name of a file stand under each other.
const SIDE_BY_SIDE: f32 = 520.0;

#[derive(Default)]
pub struct RenameTab {
    work: Option<BatchRename>,
    rule: RenameRule,
    files: Job<Vec<PathBuf>>,
    folder: Job<Vec<PathBuf>>,
}

impl RenameTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let work = self.work.get_or_insert_with(|| BatchRename::start(app.refresher()));
        if let Some(files) = self.files.take().filter(|files| !files.is_empty()) {
            work.use_files(files);
        }
        if let Some(folder) = self.folder.take().and_then(|folder| folder.into_iter().next()) {
            work.use_folder(folder);
        }
        let dropped: Vec<PathBuf> = ui.input(|input| input.raw.dropped_files.iter().map(|file| file.path().to_owned()).collect());
        if !dropped.is_empty() {
            work.use_files(dropped);
        }

        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            if Button::new("Choose files\u{2026}").show(ui).clicked() {
                app.ask_for_files(&mut self.files, Ask { title: "Choose files to rename", choose: Choose::Files, kinds: &[] });
            }
            if Button::new("Choose a folder\u{2026}").show(ui).clicked() {
                let title = "Choose a folder to rename what is in it";
                app.ask_for_files(&mut self.folder, Ask { title, choose: Choose::Folder, kinds: &[] });
            }
        });
        ui.add_space(4.0);
        hint(ui, "Or drop files and folders on this window.");
        ui.add_space(14.0);

        let before = self.rule.clone();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
            let width = ((ui.available_width() - 12.0) / 2.0).clamp(170.0, 330.0);
            text_field(ui, "Find", &mut self.rule.find, "Find", width);
            text_field(ui, "Replace with", &mut self.rule.replace, "Replace with", width);
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(20.0, 4.0);
            checkbox(ui, &mut self.rule.match_case, "Match case");
            checkbox(ui, &mut self.rule.include_extension, "Change file extensions too");
            checkbox(ui, &mut self.rule.regex, "Regular expression");
        });
        if self.rule != before {
            work.set_rule(self.rule.clone());
        }
        ui.add_space(12.0);

        let now = work.snapshot();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            if Button::new("Rename").primary().enabled(now.can_rename).show(ui).clicked() {
                work.rename();
            }
            if now.can_undo && Button::new("Undo").icon(icon::UNDO).name("Undo the last rename").show(ui).clicked() {
                work.undo();
            }
            hint(ui, &now.summary);
        });
        if !now.items.is_empty() {
            ui.add_space(10.0);
            inset(ui, |ui| names(ui, &now.items));
        }
    }
}

fn names(ui: &mut Ui, items: &[RenameItem]) {
    let wide = ui.available_width() >= SIDE_BY_SIDE;
    let height = if wide { LINE } else { LINE * 2.0 };
    let room = (ui.ctx().content_rect().bottom() - ui.cursor().top() - 60.0).max(220.0);
    // Only the lines on screen are drawn: a folder can hold thousands.
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical().id_salt("names").max_height(room).auto_shrink([false, true]).show_rows(ui, height, items.len(), |ui, rows| {
        for item in &items[rows] {
            name(ui, item, height, wide);
        }
    });
}

fn name(ui: &mut Ui, item: &RenameItem, height: f32, wide: bool) {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let (after, color): (&str, Color32) = match item.problem {
        Some(problem) => (problem, p.warn),
        None if item.changes() => (&item.new_name, p.accent),
        None => ("No change", p.muted),
    };
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{}: {after}", item.old_name)));
    let font = fonts::regular(fonts::BODY);
    let middle = rect.center().x;
    let (old, new) = if wide {
        (Rect::from_min_max(rect.min, pos2(middle - 24.0, rect.bottom())), Rect::from_min_max(pos2(middle + 8.0, rect.top()), rect.max))
    } else {
        let half = rect.center().y;
        (Rect::from_min_max(rect.min, pos2(rect.right(), half)), Rect::from_min_max(pos2(rect.left() + 18.0, half), rect.max))
    };
    clipped_text(ui, old, &item.old_name, font.clone(), if item.changes() { p.text } else { p.muted });
    if wide && item.changes() {
        ui.painter().text(pos2(middle - 8.0, rect.center().y), Align2::CENTER_CENTER, icon::CHEVRON_RIGHT, fonts::icons(10.0), p.muted);
    }
    clipped_text(ui, new, after, font, color);
    response.on_hover_text(item.path.display().to_string());
}

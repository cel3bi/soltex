//! What the Desktop page has besides Windows' own settings: groups, widgets, and a video behind the icons.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Key, Ui};
use soltex_desktop::{
    ARRANGE, DesktopWidgetKind, GROUPS_ABOUT, ICONS_NOT_CHANGED, MAXIMUM_TITLE, SHOW_ICONS, desktop_icons_hidden, set_desktop_icons_hidden,
};
use soltex_ui::{Button, Palette, Row, Tone, icon, icon_button, notice, text_field};

use crate::app::{Action, App};
use crate::dialogs::{Ask, Choose};
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;

const ADD: &str = "Add a group";
const VIDEO: &str = "Video background";
const VIDEOS: &[(&str, &str)] = &[("Videos", "*.mp4;*.wmv;*.mov;*.m4v;*.avi"), ("All files", "*.*")];

#[derive(Default)]
pub struct DesktopPanel {
    icons_shown: bool,
    /// The group whose name is being changed, and the text so far.
    renaming: Option<(String, String)>,
    folder: Job<Vec<PathBuf>>,
    video: Job<Vec<PathBuf>>,
}

impl DesktopPanel {
    /// File Explorer's own menu can hide the icons too.
    pub fn refresh(&mut self) {
        self.icons_shown = !desktop_icons_hidden();
    }

    pub fn groups(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let p = Palette::of(ui);
        let status = app.desktop_status();
        let settings = app.desktop();
        if let Some(problem) = &status.problem {
            notice(ui, Tone::Warn, problem, |ui| {
                if Button::new("Try again").show(ui).clicked() {
                    app.retry_desktop();
                }
            });
            ui.add_space(8.0);
        }
        for group in settings.groups.0.iter() {
            let detail = group.detail();
            let problem = status.group_problem(&group.id).unwrap_or_default();
            let row =
                Row::new(&group.title).anchor(&group.id).hint(&detail).icon(if group.folder.is_some() { icon::FOLDER } else { icon::APP });
            row.status(p.warn, problem).show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if self.renaming.as_ref().is_some_and(|(id, _)| *id == group.id) {
                    self.name(ui, app, &group.id);
                    return;
                }
                if icon_button(ui, icon::DELETE, &format!("Remove {}", group.title)).clicked() {
                    let was = group.clone();
                    app.set_desktop(settings.clone().without_group(&group.id));
                    let back: Action = Arc::new(move |app: &Arc<App>| {
                        let mut settings = app.desktop();
                        if settings.can_add_group() && settings.groups.get(&was.id).is_none() {
                            settings.groups.0.push(was.clone());
                            app.set_desktop(settings);
                        }
                    });
                    let text = format!("{} is no longer on the desktop. Its files stay where they are.", group.title);
                    app.offer(Tone::Info, "Desktop", text, Some(("Undo", back)));
                }
                if icon_button(ui, icon::EDIT, &format!("Rename {}", group.title)).clicked() {
                    self.renaming = Some((group.id.clone(), group.title.clone()));
                }
            });
        }
        if let Some(folder) = self.folder.take().and_then(|files| files.into_iter().next()) {
            app.set_desktop(app.desktop().with_new_group(Some(&folder.to_string_lossy())));
        }
        let room = settings.can_add_group();
        let hint = if room { GROUPS_ABOUT } else { "There is no room for more groups." };
        Row::new(ADD).hint(hint).last().show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let folder = Button::new("Show a folder\u{2026}").tip("Shows a folder's files and keeps them up to date.");
            if folder.enabled(room && !self.folder.running()).show(ui).clicked() {
                app.ask_for_files(&mut self.folder, Ask { title: "Folder to show on the desktop", choose: Choose::Folder, kinds: &[] });
            }
            if Button::new("Empty group").tip("Drop files, folders or shortcuts on it.").enabled(room).show(ui).clicked() {
                app.set_desktop(settings.clone().with_new_group(None));
            }
        });
    }

    /// The name while it is changed. Enter and leaving the box keep it, Escape doesn't.
    fn name(&mut self, ui: &mut Ui, app: &Arc<App>, id: &str) {
        let Some((_, text)) = &mut self.renaming else { return };
        let keep = Button::new("Save").name("Save the name").show(ui).clicked();
        let field = text_field(ui, "Group name", text, "", 220.0);
        text.truncate(text.char_indices().nth(MAXIMUM_TITLE).map_or(text.len(), |(end, _)| end));
        if !field.has_focus() && !field.lost_focus() && !keep {
            field.request_focus();
            ui.ctx().request_repaint();
        }
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            self.renaming = None;
        } else if keep || field.lost_focus() {
            let title = text.trim().to_owned();
            self.renaming = None;
            if !title.is_empty() {
                app.set_desktop(app.desktop().with_title(id, &title));
            }
        }
    }

    pub fn widgets(ui: &mut Ui, app: &Arc<App>) {
        let settings = app.desktop();
        for (index, kind) in DesktopWidgetKind::ALL.into_iter().enumerate() {
            let mut shown = settings.widgets.shows(kind);
            let row = Row::new(kind.title());
            let row = if index + 1 == DesktopWidgetKind::ALL.len() { row.last() } else { row };
            if row.switch(ui, &mut shown) {
                app.set_desktop(if shown { settings.clone().with_widget(kind) } else { settings.clone().without_widget(kind) });
            }
        }
    }

    pub fn layout(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let settings = app.desktop();
        let mut arrange = settings.arrange.0;
        ui.add_enabled_ui(settings.has_surfaces() || arrange, |ui| {
            let hint = "Drag them by the title; drag an edge to resize. Turn this off when everything is in place.";
            if Row::new(ARRANGE).hint(hint).switch(ui, &mut arrange) {
                app.set_desktop(settings.clone().with_arrange(arrange));
            }
        });
        if Row::new(SHOW_ICONS).last().switch(ui, &mut self.icons_shown) {
            if !set_desktop_icons_hidden(!self.icons_shown) {
                app.show(Tone::Warn, "Desktop", ICONS_NOT_CHANGED);
            }
            self.refresh();
        }
    }

    pub fn wallpaper(&mut self, ui: &mut Ui, app: &Arc<App>) {
        if let Some(video) = self.video.take().and_then(|files| files.into_iter().next()) {
            app.set_desktop(app.desktop().with_wallpaper(Some(&video.to_string_lossy())));
        }
        let settings = app.desktop();
        let status = app.desktop_status();
        let video = settings.wallpaper.0.as_deref();
        let words = status.wallpaper.note(video);
        Row::new(VIDEO).hint(&words).last().show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::new("Choose video\u{2026}").enabled(!self.video.running()).show(ui).clicked() {
                app.ask_for_files(&mut self.video, Ask { title: "Video for the desktop", choose: Choose::File, kinds: VIDEOS });
            }
            if video.is_some() && Button::new("Remove").quiet().name("Remove the video background").show(ui).clicked() {
                app.set_desktop(settings.clone().with_wallpaper(None));
            }
            if status.wallpaper.problem().is_some() && Button::new("Try again").quiet().show(ui).clicked() {
                app.retry_desktop();
            }
        });
    }
}

pub fn entries() -> Vec<Entry> {
    let page = Destination::Desktop;
    let mut entries = vec![
        Entry::new(page, ADD, "Desktop, Groups", "desktop groups fences folder shortcuts portal organize icons box"),
        Entry::new(page, ARRANGE, "Desktop, Layout", "arrange drag layout position"),
        Entry::new(page, SHOW_ICONS, "Desktop, Layout", "hide desktop icons show"),
        Entry::new(page, VIDEO, "Desktop, Live wallpaper", "deskscapes video wallpaper animated background moving"),
    ];
    let words = "desktop widget rainmeter clock time date cpu memory network speed meter";
    entries.extend(DesktopWidgetKind::ALL.map(|kind| Entry::new(page, kind.title(), "Desktop, Widgets", words)));
    entries
}

//! Every Windows setting Soltex changed, newest first, with undo.

use std::sync::Arc;

use egui::Ui;
use soltex_customize::{HistoryEntry, Setting, TakesEffect, UndoOutcome, UndoResult, setting};
use soltex_ui::{Button, Row, Tone, confirm, hint, page};

use super::Page;
use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;
use crate::system;

const SHOWN: usize = 300;

#[derive(Default)]
pub struct HistoryPage {
    entries: Vec<HistoryEntry>,
    undoable: Vec<&'static Setting>,
    read: bool,
    focused: bool,
    last_seen: u64,
    undo: Job<Vec<UndoResult>>,
    asking: bool,
    /// The keyboard was on an Undo button that is gone now: it moves to the one at this place.
    keyboard_to: Option<usize>,
}

fn count(number: usize, noun: &str) -> String {
    format!("{number} {noun}{}", if number == 1 { "" } else { "s" })
}

impl HistoryPage {
    fn refresh(&mut self, app: &App) {
        if let Some(engine) = app.changes() {
            self.entries = engine.history(SHOWN);
            self.undoable = engine.undoable();
        }
        // What the administrator helper did is listed too; it is undone on Home.
        if let Some(administrator) = app.administrator() {
            self.entries.extend(administrator.history(SHOWN));
            self.entries.sort_by_key(|entry| std::cmp::Reverse(entry.at));
            self.entries.truncate(SHOWN);
        }
    }

    fn start(&mut self, app: &App, settings: Vec<&'static Setting>) {
        let Some(engine) = app.changes().filter(|_| !self.undo.running()) else { return };
        let engine = Arc::clone(engine);
        self.undo.start(app, move || engine.undo_many(&settings));
    }

    fn finish(&mut self, app: &App) {
        let Some(results) = self.undo.take() else { return };
        let failed = results.iter().filter(|result| result.outcome == UndoOutcome::Failed).count();
        let restored = results.iter().filter(|result| result.outcome == UndoOutcome::Restored);
        if restored.clone().any(|result| result.setting.takes_effect == TakesEffect::ExplorerRestart) {
            app.explorer.set(true);
        }
        let text = match &results[..] {
            [one] => format!("{}: {}", one.setting.title, one.message),
            _ if failed > 0 => format!("{} undone. {failed} could not be undone; see the list.", restored.count()),
            _ => format!("{} undone.", restored.count()),
        };
        app.show(if failed > 0 { Tone::Warn } else { Tone::Good }, "History", text);
        self.refresh(app);
    }
}

impl Page for HistoryPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::History
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        // Not drawn in the last frame: the page was just opened.
        let frame = ui.ctx().cumulative_frame_nr();
        let focused = ui.input(|input| input.focused);
        if !self.read || frame > self.last_seen + 1 || (focused && !self.focused) {
            self.read = true;
            self.refresh(app);
        }
        (self.last_seen, self.focused) = (frame, focused);
        self.finish(app);

        let busy = self.undo.running();
        let mut ask = false;
        let actions = |ui: &mut Ui| {
            if !self.undoable.is_empty() {
                ask = Button::new("Undo all").enabled(!busy).show(ui).clicked();
            }
        };
        let mut chosen = None;
        page(ui, "History", false, actions, |ui| {
            if self.entries.is_empty() {
                hint(ui, "Nothing here yet. Windows settings you change in Soltex are listed here, so you can undo them.");
                return;
            }
            hint(ui, &format!("{} recorded; {} can be undone.", count(self.entries.len(), "change"), self.undoable.len()));
            ui.add_space(8.0);
            let mut place = 0;
            for (index, entry) in self.entries.iter().enumerate() {
                let about = format!("{} \u{b7} {}", system::when(entry.at), entry.summary);
                let anchor = format!("{index}");
                let row = Row::new(&entry.title).hint(&about).anchor(&anchor);
                let row = if index + 1 == self.entries.len() { row.last() } else { row };
                row.show(ui, |ui| {
                    if !entry.can_undo {
                        return;
                    }
                    let undo = Button::new("Undo").name(&format!("Undo {}", entry.title)).enabled(!busy).show(ui);
                    if !busy && self.keyboard_to == Some(place) {
                        self.keyboard_to = None;
                        undo.request_focus();
                        ui.ctx().request_repaint();
                    }
                    if undo.clicked() {
                        chosen = Some((entry.id.clone(), undo.has_focus().then_some(place)));
                    }
                    place += 1;
                });
            }
        });
        if let Some((id, keyboard)) = chosen
            && let Some(setting) = setting(&id)
        {
            self.keyboard_to = keyboard;
            self.start(app, vec![setting]);
        }
        self.asking |= ask;
        if self.asking {
            let text = format!("Undo {}? Anything you or another app changed since stays as it is.", count(self.undoable.len(), "change"));
            if let Some(yes) = confirm(ui.ctx(), "Undo all", &text, "Undo all", false) {
                self.asking = false;
                if yes {
                    self.start(app, self.undoable.clone());
                }
            }
        }
    }

    fn entries(&self) -> Vec<Entry> {
        vec![Entry::page(Destination::History, "Undo a change", "history revert restore reset put back windows defaults")]
    }
}

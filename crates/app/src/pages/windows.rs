//! The pages with Windows' own settings: Taskbar, Start, File Explorer, Appearance, Multitasking, Desktop and Privacy.
//!
//! Reading a page's settings takes a few registry reads, so it is done as the page opens, when the window comes back to
//! the front and after every change. Changes run one after the other on another thread; a control shows its new choice
//! at once and goes back if Windows refuses.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use egui::{Response, Ui};
use soltex_customize::{self as customize, Panel, Setting, SettingState, TakesEffect, UndoOutcome};
use soltex_ui::{Palette, Row, Tone, icon, icon_button, link, page, section, segmented, select, switch};

use super::Page;
use super::desktop::{self, DesktopPanel};
use super::explorer::ExplorerReminder;
use super::extras::{self, Extras};
use super::taskbar::{self, TaskbarPanel};
use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::settings::{DARK_MODE_SCHEDULE, Destination};
use crate::system;

#[derive(Clone, Copy)]
enum Change {
    Choose(&'static Setting, usize),
    Undo(&'static Setting),
}

impl Change {
    fn setting(self) -> &'static Setting {
        match self {
            Self::Choose(setting, _) | Self::Undo(setting) => setting,
        }
    }
}

/// How a change went: what to say under the row, if anything.
struct Outcome {
    note: Option<(Tone, String)>,
    needs_explorer: bool,
}

#[derive(Default)]
pub struct WindowsPage {
    shown: Option<Destination>,
    focused: bool,
    /// [`App::changed_elsewhere`] when the states were read.
    seen: u64,
    states: HashMap<&'static str, SettingState>,
    waiting: VecDeque<Change>,
    running: Option<Change>,
    work: Job<Outcome>,
    notes: HashMap<&'static str, (Tone, String)>,
    explorer: ExplorerReminder,
    /// The row whose Undo button was used from the keyboard and is gone now: its control takes the keyboard.
    keyboard_to: Option<&'static str>,
    taskbar: TaskbarPanel,
    extras: Extras,
    desktop: DesktopPanel,
    /// Automatic dark mode sets two of the rows.
    scheduled: bool,
}

fn page_of(page: Destination) -> Option<customize::Page> {
    Some(match page {
        Destination::Taskbar => customize::Page::Taskbar,
        Destination::Start => customize::Page::Start,
        Destination::Explorer => customize::Page::FileExplorer,
        Destination::Appearance => customize::Page::Appearance,
        Destination::Multitasking => customize::Page::Multitasking,
        Destination::Desktop => customize::Page::Desktop,
        Destination::Customize => customize::Page::Privacy,
        _ => return None,
    })
}

const PAGES: [Destination; 7] = [
    Destination::Taskbar,
    Destination::Start,
    Destination::Explorer,
    Destination::Appearance,
    Destination::Multitasking,
    Destination::Desktop,
    Destination::Customize,
];

impl WindowsPage {
    fn refresh(&mut self, app: &App, page: customize::Page) {
        if let Some(engine) = app.changes() {
            self.states.extend(engine.inspect_all(page.settings()).into_iter().map(|state| (state.setting.id, state)));
        }
    }

    /// Takes the result of the change that ran and starts the next one.
    fn work_through(&mut self, app: &Arc<App>, page: customize::Page) {
        if let Some(change) = self.running {
            let outcome = self.work.take();
            if self.work.running() {
                return;
            }
            let id = change.setting().id;
            let outcome = outcome.unwrap_or(Outcome {
                note: Some((Tone::Bad, "Something went wrong. The crash report is in Settings.".to_owned())),
                needs_explorer: false,
            });
            match outcome.note {
                Some((tone, text)) => {
                    if tone == Tone::Bad {
                        app.log(Tone::Warn, page.title(), format!("{}: {text}", change.setting().title));
                    }
                    self.notes.insert(id, (tone, text));
                }
                None => _ = self.notes.remove(id),
            }
            if outcome.needs_explorer {
                app.explorer.set(true);
            }
            self.running = None;
            self.refresh(app, page);
        }
        let Some(engine) = app.changes() else { return self.waiting.clear() };
        if let Some(change) = self.waiting.pop_front() {
            self.running = Some(change);
            let engine = Arc::clone(engine);
            self.work.start(app, move || make(&engine, change));
        }
    }

    /// The choice a row shows: the one asked for last, or what is set.
    fn choice(&self, setting: &Setting) -> Option<usize> {
        let asked = self.waiting.iter().rev().chain(&self.running).find(|change| change.setting().id == setting.id);
        match asked {
            Some(Change::Choose(_, choice)) => Some(*choice),
            _ => self.states.get(setting.id).and_then(|state| state.choice),
        }
    }

    fn ask(&mut self, change: Change) {
        // Only the last answer for a row counts.
        self.waiting.retain(|waiting| waiting.setting().id != change.setting().id);
        self.waiting.push_back(change);
    }

    fn row(&mut self, ui: &mut Ui, setting: &'static Setting, uri: Option<&str>, last: bool) {
        let Some(state) = self.states.get(setting.id) else { return };
        let p = Palette::of(ui);
        let scheduled = self.scheduled && customize::set_by_schedule(setting);
        let (enabled, blocked, can_undo) = (state.enabled(scheduled), state.blocked_by_windows, state.can_undo);
        let state_note = state.row_note(scheduled);
        // What just happened comes first; a refusal already says so itself.
        let (color, text) = match (self.notes.get(setting.id), state_note) {
            (Some((tone, text)), note) if !blocked => {
                (tone_color(&p, *tone), note.map_or_else(|| text.clone(), |note| format!("{text} {note}")))
            }
            (_, Some(note)) => (if blocked { p.warn } else { p.muted }, note),
            _ => (p.muted, String::new()),
        };
        let row = Row::new(setting.title).hint(setting.hint).status(color, &text);
        let row = if last { row.last() } else { row };
        let mut choice = self.choice(setting);
        let mut asked = None;
        let take_keyboard = self.keyboard_to == Some(setting.id) && !can_undo;
        row.show(ui, |ui| {
            let control = ui.add_enabled_ui(enabled, |ui| choices(ui, setting, &mut choice)).inner;
            if control.changed()
                && let Some(choice) = choice
            {
                asked = Some((Change::Choose(setting, choice), false));
            }
            if take_keyboard {
                control.request_focus();
                ui.ctx().request_repaint();
            }
            if can_undo {
                let undo = icon_button(ui, icon::UNDO, &format!("Undo {}", setting.title));
                if undo.clicked() {
                    asked = Some((Change::Undo(setting), undo.has_focus()));
                }
            }
            if let Some(uri) = uri.filter(|_| blocked)
                && link(ui, "Windows Settings").clicked()
            {
                system::open(uri);
            }
        });
        if take_keyboard {
            self.keyboard_to = None;
        }
        if let Some((change, keyboard)) = asked {
            self.ask(change);
            self.keyboard_to = keyboard.then_some(setting.id);
            ui.ctx().request_repaint();
        }
    }

    fn panel(&mut self, ui: &mut Ui, app: &Arc<App>, panel: Panel) {
        match panel {
            Panel::TaskbarLook => self.taskbar.look(ui, app),
            Panel::TaskbarDetails => self.taskbar.details(ui, app),
            Panel::AutoHide => self.taskbar.behavior(ui, app),
            Panel::StartFolders => self.extras.start_folders(ui, app),
            Panel::DarkModeSchedule => Extras::dark_mode(ui, app),
            Panel::PointerScheme => self.extras.pointer(ui, app),
            Panel::DesktopGroups => self.desktop.groups(ui, app),
            Panel::DesktopWidgets => DesktopPanel::widgets(ui, app),
            Panel::DesktopLayout => self.desktop.layout(ui, app),
            Panel::LiveWallpaper => self.desktop.wallpaper(ui, app),
        }
    }
}

fn tone_color(p: &Palette, tone: Tone) -> egui::Color32 {
    match tone {
        Tone::Info => p.muted,
        Tone::Good => p.good,
        Tone::Warn => p.warn,
        Tone::Bad => p.bad,
    }
}

/// Runs on the worker thread.
fn make(engine: &customize::ChangeEngine, change: Change) -> Outcome {
    match change {
        Change::Choose(setting, choice) => {
            let result = engine.apply_choice(setting, choice);
            let applied = result.outcome == customize::ChangeOutcome::Applied;
            let note = if result.failed() {
                Some((Tone::Bad, result.message))
            } else {
                // A change that shows at once needs no words.
                (applied && !matches!(setting.takes_effect, TakesEffect::Immediately | TakesEffect::ExplorerRestart))
                    .then_some((Tone::Good, result.message))
            };
            Outcome { note, needs_explorer: applied && setting.takes_effect == TakesEffect::ExplorerRestart }
        }
        Change::Undo(setting) => {
            let result = engine.undo(setting);
            let restored = result.outcome == UndoOutcome::Restored;
            let tone = match result.outcome {
                UndoOutcome::Restored => Tone::Good,
                UndoOutcome::Failed => Tone::Bad,
                UndoOutcome::ChangedSince | UndoOutcome::NothingToUndo => Tone::Info,
            };
            Outcome { note: Some((tone, result.message)), needs_explorer: restored && setting.takes_effect == TakesEffect::ExplorerRestart }
        }
    }
}

/// A switch, a few choices side by side, or a list.
fn choices(ui: &mut Ui, setting: &Setting, choice: &mut Option<usize>) -> Response {
    if setting.is_switch {
        let mut on = *choice == Some(1);
        let response = switch(ui, &mut on, setting.title);
        if response.changed() {
            *choice = Some(usize::from(on));
        }
        return response;
    }
    let letters: usize = setting.choices.iter().map(|choice| choice.label.chars().count()).sum();
    if setting.choices.len() <= 3 && letters <= 24 {
        let labels: Vec<(Option<usize>, &str)> =
            setting.choices.iter().enumerate().map(|(index, choice)| (Some(index), choice.label)).collect();
        segmented(ui, setting.title, choice, &labels)
    } else {
        let labels: Vec<(Option<usize>, String)> =
            setting.choices.iter().enumerate().map(|(index, choice)| (Some(index), choice.label.to_owned())).collect();
        select(ui, setting.title, choice, &labels, 230.0)
    }
}

impl Page for WindowsPage {
    fn handles(&self, page: Destination) -> bool {
        page_of(page).is_some()
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, destination: Destination) {
        let Some(windows) = page_of(destination) else { return };
        let focused = ui.input(|input| input.focused);
        if self.shown != Some(destination) {
            self.shown = Some(destination);
            self.notes.clear();
            self.keyboard_to = None;
            self.refresh(app, windows);
            self.extras.refresh(app, destination);
            self.desktop.refresh();
            self.taskbar.read_auto_hide(app);
        } else if (focused && !self.focused) || self.seen != app.changed_elsewhere() {
            // Another app or Windows Settings may have changed something.
            self.refresh(app, windows);
            self.extras.refresh(app, destination);
            self.desktop.refresh();
            self.taskbar.read_auto_hide(app);
        }
        (self.focused, self.seen) = (focused, app.changed_elsewhere());
        self.scheduled = app.settings.get(&DARK_MODE_SCHEDULE);
        self.work_through(app, windows);

        let uri = windows.settings_uri();
        let actions = |ui: &mut Ui| {
            if let Some(uri) = uri
                && link(ui, "Windows settings").clicked()
            {
                system::open(uri);
            }
        };
        page(ui, windows.title(), false, actions, |ui| {
            self.explorer.ui(ui, app);
            for part in windows.sections() {
                section(ui, part.heading, part.credit.unwrap_or_default());
                if let Some(panel) = part.panel {
                    self.panel(ui, app, panel);
                }
                for (index, setting) in part.settings.iter().enumerate() {
                    self.row(ui, setting, uri, index + 1 == part.settings.len());
                }
            }
        });
    }

    fn entries(&self) -> Vec<Entry> {
        let mut entries = taskbar::entries();
        entries.extend(extras::entries());
        entries.extend(desktop::entries());
        for destination in PAGES {
            let Some(page) = page_of(destination) else { continue };
            for section in page.sections() {
                for setting in &section.settings {
                    let words: Vec<&str> = setting.search_words().collect();
                    entries.push(Entry::new(
                        destination,
                        setting.title,
                        &format!("{}, {}", page.title(), section.heading),
                        &words.join(" "),
                    ));
                }
            }
        }
        entries
    }
}

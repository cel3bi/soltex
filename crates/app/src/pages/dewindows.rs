//! The De-Windows rows of Home: the quiet set for this account, and the full one that needs an administrator.
//! Both list what would change, item by item, before anything is changed.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Response, Ui};
use soltex_customize::{
    ChangeResult, HistoryEntry, ProfileState, Setting, SystemAct, SystemChanges, SystemItemStatus, SystemResponse, SystemState,
    TakesEffect, UndoOutcome, UndoResult, state_summary,
};
use soltex_ui::{Button, Palette, Row, Tone, checkbox, confirm, fonts, hint, inset, link};

use crate::app::App;
use crate::job::Job;
use crate::system;

/// Reading the state of the full set starts a few dozen lookups, so switching pages back and forth reuses it for a while.
const REREAD_AFTER: Duration = Duration::from_secs(30);

/// Full De-Windows: reading needs no rights; changing asks Windows for them. Everything but `unavailable` is slow.
pub trait Administrator: Send + Sync {
    fn unavailable(&self) -> Option<&'static str>;
    fn inspect(&self) -> io::Result<Vec<SystemItemStatus>>;
    fn run(&self, act: SystemAct, ids: &[&'static str]) -> SystemResponse;
    fn history(&self, limit: usize) -> Vec<HistoryEntry>;
}

impl Administrator for SystemChanges {
    fn unavailable(&self) -> Option<&'static str> {
        self.unavailable_reason()
    }
    fn inspect(&self) -> io::Result<Vec<SystemItemStatus>> {
        Ok(self.inspector()?.inspect_all())
    }
    fn run(&self, act: SystemAct, ids: &[&'static str]) -> SystemResponse {
        SystemChanges::run(self, act, ids)
    }
    fn history(&self, limit: usize) -> Vec<HistoryEntry> {
        self.inspector().map(|engine| engine.history(limit)).unwrap_or_default()
    }
}

enum Done {
    Applied(Vec<ChangeResult>),
    Undone(Vec<UndoResult>),
}

/// The set for this account.
#[derive(Default)]
struct Account {
    state: Option<ProfileState>,
    /// The open list: what would change, and whether it is ticked.
    plan: Option<Vec<(&'static Setting, bool)>>,
    work: Job<Done>,
    asking: bool,
    keyboard: bool,
}

/// The set that needs an administrator.
#[derive(Default)]
struct Full {
    states: Vec<SystemItemStatus>,
    problem: Option<String>,
    read: Option<(Instant, u64)>,
    reading: Job<io::Result<Vec<SystemItemStatus>>>,
    plan: Option<Vec<(SystemItemStatus, bool)>>,
    work: Job<(SystemAct, SystemResponse)>,
    result: Option<(bool, String)>,
    asking: bool,
    keyboard: bool,
}

#[derive(Default)]
pub struct DeWindows {
    account: Account,
    full: Full,
}

fn changes(count: usize) -> String {
    format!("{count} change{}", if count == 1 { "" } else { "s" })
}

/// The buttons of a row: Review opens and closes the list, Undo asks first. The keyboard comes back here when a list closes.
/// `undo` is `None` when there is nothing to undo, and says whether it can be pressed otherwise.
fn row_buttons(
    ui: &mut Ui,
    name: &str,
    can_review: bool,
    open: bool,
    undo: Option<bool>,
    keyboard: &mut bool,
) -> (Response, Option<Response>) {
    let label = if open { "Close" } else { "Review" };
    let review = Button::new(label).name(&format!("{label} {name}")).enabled(can_review || open).show(ui);
    let can_undo = undo == Some(true);
    let undo = undo.map(|enabled| Button::new("Undo").name(&format!("Undo {name}")).enabled(enabled).show(ui));
    // While a change runs there is nothing to give it to.
    if *keyboard && (can_review || can_undo) {
        *keyboard = false;
        match &undo {
            Some(undo) if !can_review => undo.request_focus(),
            _ => review.request_focus(),
        }
        // The ring shows with the next drawing.
        ui.ctx().request_repaint();
    }
    (review, undo)
}

/// Whether what was just pressed was pressed with a key. After a click, a focus ring somewhere else would only confuse.
fn by_keyboard(ui: &Ui) -> bool {
    !ui.input(|input| input.pointer.any_released())
}

/// Apply and Cancel under a list. Returns true for Apply, false for Cancel.
fn plan_buttons(ui: &mut Ui, ticked: usize, note: &str) -> Option<bool> {
    ui.add_space(10.0);
    let mut answer = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if Button::new(&format!("Apply {}", changes(ticked))).primary().enabled(ticked > 0).show(ui).clicked() {
            answer = Some(true);
        }
        if Button::new("Cancel").quiet().show(ui).clicked() {
            answer = Some(false);
        }
        if !note.is_empty() {
            hint(ui, note);
        }
    });
    ui.add_space(10.0);
    answer
}

impl Account {
    fn refresh(&mut self, app: &App) {
        self.state = app.changes().map(|engine| engine.profile());
    }

    fn finish(&mut self, app: &App) {
        let Some(done) = self.work.take() else { return };
        self.refresh(app);
        let (restart, problem) = match done {
            Done::Applied(results) => {
                let failed: Vec<String> = results
                    .iter()
                    .filter(|result| result.failed())
                    .map(|result| format!("{} ({})", result.setting.title, result.message))
                    .collect();
                let restart = results.iter().any(|result| !result.failed() && result.setting.takes_effect == TakesEffect::ExplorerRestart);
                (restart, (!failed.is_empty()).then(|| format!("Not changed: {}", failed.join("; "))))
            }
            Done::Undone(results) => {
                let of = |outcome| results.iter().filter(move |result| result.outcome == outcome);
                let restart = of(UndoOutcome::Restored).any(|result| result.setting.takes_effect == TakesEffect::ExplorerRestart);
                let failed: Vec<&str> = of(UndoOutcome::Failed).map(|result| result.setting.title).collect();
                let kept = of(UndoOutcome::ChangedSince).count();
                let mut parts = Vec::new();
                if kept > 0 {
                    parts.push(format!("{kept} kept because they changed since."));
                }
                if !failed.is_empty() {
                    parts.push(format!("Could not undo: {}.", failed.join("; ")));
                }
                (restart, (!parts.is_empty()).then(|| parts.join(" ")))
            }
        };
        if restart {
            app.explorer.set(true);
        }
        if let Some(problem) = problem {
            app.show(Tone::Warn, "De-Windows", problem);
        }
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        self.finish(app);
        let Some(state) = &self.state else { return };
        let p = Palette::of(ui);
        let busy = self.work.running();
        let summary = if busy { "Working\u{2026}".to_owned() } else { state.summary() };
        let done = state.pending.is_empty();
        let color = if done && !busy { p.good } else { p.muted };
        let row = Row::new("De-Windows")
            .hint("Ads, tips, web results in search and extra diagnostics off, for your account.")
            .status(color, &summary);
        let (review, undo) = row.show(ui, |ui| {
            row_buttons(
                ui,
                "De-Windows",
                !busy && !done,
                self.plan.is_some(),
                (!state.undoable.is_empty()).then_some(!busy),
                &mut self.keyboard,
            )
        });
        if review.clicked() {
            self.plan = if self.plan.is_some() { None } else { Some(state.pending.iter().map(|setting| (*setting, true)).collect()) };
        }
        self.asking |= undo.is_some_and(|undo| undo.clicked());

        if let Some(plan) = &mut self.plan {
            let answer = inset(ui, |ui| {
                quiet_list(ui, plan);
                plan_buttons(ui, plan.iter().filter(|(_, ticked)| *ticked).count(), "")
            });
            if let Some(apply) = answer {
                let chosen: Vec<&'static Setting> = plan.iter().filter(|(_, ticked)| *ticked).map(|(setting, _)| *setting).collect();
                self.plan = None;
                self.keyboard = by_keyboard(ui);
                if let Some(engine) = app.changes().filter(|_| apply) {
                    let engine = Arc::clone(engine);
                    self.work.start(app, move || Done::Applied(engine.apply_profile(&chosen)));
                }
            }
        }
        if self.asking {
            let undoable = self.state.as_ref().map(|state| state.undoable.clone()).unwrap_or_default();
            let text = format!("Undo {}? Anything changed since stays as it is.", changes(undoable.len()));
            if let Some(yes) = confirm(ui.ctx(), "Undo De-Windows", &text, "Undo", false) {
                self.asking = false;
                self.keyboard = by_keyboard(ui);
                if let Some(engine) = app.changes().filter(|_| yes) {
                    let engine = Arc::clone(engine);
                    self.work.start(app, move || Done::Undone(engine.undo_many(&undoable)));
                }
            }
        }
    }
}

impl Full {
    fn refresh(&mut self, app: &App) {
        let Some(admin) = app.administrator() else { return };
        let runs = app.administrator_runs();
        let stale = self.read.is_none_or(|(at, seen)| at.elapsed() > REREAD_AFTER || seen != runs);
        if stale && !self.reading.running() {
            self.read = Some((Instant::now(), runs));
            self.reading.start(app, move || admin.inspect());
        }
    }

    fn finish(&mut self, app: &App) {
        match self.reading.take() {
            Some(Ok(states)) => (self.states, self.problem) = (states, None),
            Some(Err(error)) => {
                self.read = None;
                self.problem = Some(format!("Could not read the current state: {error}"));
            }
            None => {}
        }
        if let Some((act, response)) = self.work.take() {
            self.result = Some((response.error.is_none() && response.results.iter().all(|result| result.ok), response.message(act)));
            self.read = None;
            self.refresh(app);
        }
        // The helper also runs from the offer to put settings back.
        if self.read.is_some_and(|(_, seen)| seen != app.administrator_runs()) {
            self.refresh(app);
        }
    }

    fn run(&mut self, app: &App, act: SystemAct, ids: Vec<&'static str>) {
        if let Some(admin) = app.administrator() {
            self.result = None;
            self.work.start(app, move || (act, admin.run(act, &ids)));
        }
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        self.finish(app);
        let p = Palette::of(ui);
        let unavailable = app.administrator().map_or(Some("Not available right now."), |admin| admin.unavailable());
        let busy = self.work.running();
        let undoable: Vec<&'static str> = self.states.iter().filter(|state| state.can_undo).map(|state| state.item.id).collect();
        let (color, status) = match (&self.problem, &self.result) {
            _ if unavailable.is_some() => (p.muted, unavailable.unwrap_or_default().to_owned()),
            _ if busy => (p.muted, "Waiting for the administrator prompt and the changes\u{2026}".to_owned()),
            (_, Some((ok, text))) => (if *ok { p.good } else { p.warn }, text.clone()),
            (Some(problem), _) => (p.warn, problem.clone()),
            _ if self.states.is_empty() => (p.muted, "Checking\u{2026}".to_owned()),
            _ => (p.muted, state_summary(&self.states)),
        };
        let about = "Telemetry services, Copilot, Recall, forced restarts, OneDrive, Edge and built-in apps, for the whole PC.";
        let usable = unavailable.is_none() && !busy && !self.states.is_empty();
        let (review, undo) = Row::new("Full De-Windows").hint(about).status(color, &status).show(ui, |ui| {
            row_buttons(ui, "Full De-Windows", usable, self.plan.is_some(), (!undoable.is_empty()).then_some(usable), &mut self.keyboard)
        });
        if review.clicked() {
            let tick = |state: &SystemItemStatus| (state.clone(), state.state.actionable() && state.item.default);
            self.plan = if self.plan.is_some() { None } else { Some(self.states.iter().map(tick).collect()) };
        }
        self.asking |= undo.is_some_and(|undo| undo.clicked());

        if let Some(plan) = &mut self.plan {
            let answer = inset(ui, |ui| {
                let mut area = None;
                for (state, ticked) in plan.iter_mut() {
                    if area != Some(state.item.area) {
                        area = Some(state.item.area);
                        area_title(ui, state.item.area.title());
                    }
                    item(ui, state, ticked);
                }
                plan_buttons(ui, plan.iter().filter(|(_, ticked)| *ticked).count(), "Windows asks for administrator permission once.")
            });
            if let Some(apply) = answer {
                let ids = plan.iter().filter(|(_, ticked)| *ticked).map(|(state, _)| state.item.id).collect();
                self.plan = None;
                self.keyboard = by_keyboard(ui);
                if apply {
                    self.run(app, SystemAct::Apply, ids);
                }
            }
        }
        if self.asking {
            let text = format!(
                "Undo {}? Windows asks for administrator permission once. Removed apps are not reinstalled.",
                changes(undoable.len())
            );
            if let Some(yes) = confirm(ui.ctx(), "Undo Full De-Windows", &text, "Undo", false) {
                self.asking = false;
                self.keyboard = by_keyboard(ui);
                if yes {
                    self.run(app, SystemAct::Undo, undoable);
                }
            }
        }
    }
}

/// The quiet set by area, in two columns where there is room.
fn quiet_list(ui: &mut Ui, plan: &mut [(&'static Setting, bool)]) {
    let mut areas: Vec<(&'static str, Vec<&mut (&'static Setting, bool)>)> = Vec::new();
    for entry in plan.iter_mut() {
        let area = entry.0.group.title();
        match areas.iter_mut().find(|(name, _)| *name == area) {
            Some((_, entries)) => entries.push(entry),
            None => areas.push((area, vec![entry])),
        }
    }
    let lines: usize = areas.iter().map(|(_, entries)| entries.len() + 1).sum();
    let two = ui.available_width() > 620.0 && areas.len() > 1;
    let mut areas = areas.into_iter().peekable();
    let gap = ui.spacing().item_spacing.x;
    soltex_ui::columns(ui, if two { 2 } else { 1 }, gap, |columns| {
        let count = columns.len();
        for (column, ui) in columns.iter_mut().enumerate() {
            let mut used = 0;
            while let Some((area, entries)) =
                areas.next_if(|(_, entries)| column + 1 == count || used == 0 || used + entries.len() <= lines / 2 + 1)
            {
                used += entries.len() + 1;
                area_title(ui, area);
                for (setting, ticked) in entries {
                    checkbox(ui, ticked, &becomes(setting));
                }
            }
        }
    });
}

/// "Advertising ID: off". The area is in the title above.
fn becomes(setting: &Setting) -> String {
    let full = setting.profile_title();
    let choice = full.rsplit_once(setting.title).map_or("", |(_, choice)| choice.trim_start_matches(':').trim());
    if choice.is_empty() { setting.title.to_owned() } else { format!("{}: {choice}", setting.title) }
}

fn area_title(ui: &mut Ui, title: &str) {
    ui.add_space(12.0);
    ui.label(egui::RichText::new(title).font(fonts::semibold(fonts::BODY)).color(Palette::of(ui).bright));
    ui.add_space(2.0);
}

/// One item of the full list: a tick box, or what is already the case.
fn item(ui: &mut Ui, state: &SystemItemStatus, ticked: &mut bool) {
    let p = Palette::of(ui);
    ui.horizontal(|ui| {
        let words = state.state.label();
        let room = if words.is_empty() { 0.0 } else { 110.0 };
        ui.add_enabled_ui(state.state.actionable(), |ui| {
            ui.set_width(ui.available_width() - room);
            // What is done already shows as ticked, and can't be changed here.
            let mut done = true;
            checkbox(ui, if state.state == SystemState::Applied { &mut done } else { ticked }, state.item.title);
        });
        if !words.is_empty() {
            let color = if state.state == SystemState::Applied { p.good } else { p.muted };
            ui.label(egui::RichText::new(words).font(fonts::regular(fonts::SMALL)).color(color));
        }
    });
    if state.item.removes_apps() && state.state != SystemState::NotPresent {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(26.0);
            match state.item.download {
                Some(address) => {
                    hint(ui, "Can't be undone here.");
                    if link(ui, &format!("Get {} again", state.item.subject)).clicked() {
                        system::open(address);
                    }
                }
                None => _ = hint(ui, "Can't be undone here. You can get it back from the Microsoft Store."),
            }
        });
        ui.add_space(4.0);
    }
}

impl DeWindows {
    /// The page was opened, or the window came back to the front.
    pub fn refresh(&mut self, app: &App) {
        self.account.refresh(app);
        self.full.refresh(app);
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        self.account.ui(ui, app);
        self.full.ui(ui, app);
    }
}

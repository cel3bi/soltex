//! Vigil: locks the PC when you walk away, while everything on it keeps running. Its settings open with the PIN.

mod alarm;
mod alerts;
mod camera;
mod desk;
mod gate;
mod locking;
mod rows;
mod screens;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use egui::Ui;
use soltex_ui::{Button, Tone, hint, icon, is_revealing, notice, page, section, tabs};
use soltex_vigil::config::Credential;
use soltex_vigil::{SettingsSession, try_out};

use self::desk::Desk;
use self::gate::{Chosen, Gate, Opened, SecretForm};
use super::Page;
use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;
use crate::vigil::{AREA, Facts};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Lock,
    Alarm,
    Alerts,
    Camera,
    Screens,
}

const TABS: [(Tab, &str); 5] =
    [(Tab::Lock, "Lock"), (Tab::Alarm, "Alarm"), (Tab::Alerts, "Alerts"), (Tab::Camera, "Camera"), (Tab::Screens, "Screens")];

fn entry(tab: Tab, title: &str, words: &str) -> Entry {
    let place = TABS.iter().find(|(other, _)| *other == tab).map_or("", |(_, name)| name);
    Entry::new(Destination::Vigil, title, &format!("Vigil, {place}"), words)
}

fn entries_of(tab: Tab) -> Vec<Entry> {
    match tab {
        Tab::Lock => locking::entries(),
        Tab::Alarm => alarm::entries(),
        Tab::Alerts => alerts::entries(),
        Tab::Camera => camera::entries(),
        Tab::Screens => screens::entries(),
    }
}

#[derive(Default)]
pub struct VigilPage {
    desk: Option<Desk>,
    facts: Facts,
    tab: Tab,
    /// The tab drawn last, to notice when another one opens.
    shown: Option<Tab>,
    focused: bool,
    /// The PIN was right. It isn't asked for again until the window closes.
    open: bool,
    gate: Gate,
    setup: Option<SecretForm>,
    first: Job<Result<SettingsSession, String>>,
    /// Trying the lock or the alarm out.
    trying: Job<Result<(), String>>,
    lock: locking::LockTab,
    alarm: alarm::AlarmTab,
    alerts: alerts::AlertsTab,
    camera: camera::CameraTab,
    screens: screens::ScreensTab,
}

impl Page for VigilPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::Vigil
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        let Some(home) = app.vigil_home() else {
            page(ui, "Vigil", false, |_| {}, |ui| hint(ui, "Windows didn't say where your app data folder is."));
            return;
        };
        let mut desk = self.desk.take().unwrap_or_else(|| Desk::new(home.clone()));
        desk.tick(ui, app);
        // Other apps, and the lock, change what is shown here.
        let focused = ui.input(|input| input.focused);
        if self.shown.is_none() || (focused && !self.focused) {
            desk.reload();
            self.facts = app.vigil_facts();
        }
        self.focused = focused;
        if let Some(Err(problem)) = self.trying.take() {
            app.show(Tone::Warn, AREA, problem);
        }
        let ready = desk.config.has_pin();
        let separate = app.separate;
        #[cfg(test)]
        let separate = separate && !crate::hub::lock(&app.made_up).vigil.posing;
        let can = ready && !separate && !self.trying.running();
        let (mut lock, mut tries) = (false, false);
        page(
            ui,
            "Vigil",
            false,
            |ui| {
                if ready {
                    lock = Button::new("Lock now").primary().icon(icon::LOCK).enabled(can).show(ui).clicked();
                    let tip = "Shows the lock for 20 seconds. Type your PIN to end it sooner.";
                    tries = Button::new("Try it").enabled(can).tip(tip).name("Try the lock").show(ui).clicked();
                }
            },
            |ui| {
                if separate {
                    notice(ui, Tone::Info, "This copy runs with a separate profile folder, so it can't lock the PC.", |_| {});
                }
                if !ready {
                    self.set_up(ui, app, &mut desk);
                } else if self.open {
                    self.tabs(ui, app, &mut desk);
                } else {
                    self.ask(ui, app, &desk);
                }
            },
        );
        if lock || tries {
            desk.save(app);
        }
        if lock {
            app.lock_pc();
        }
        if tries {
            self.try_it(app, &desk, false);
        }
        self.shown = self.shown.or(Some(self.tab));
        self.desk = Some(desk);
    }

    fn hidden(&mut self, app: &Arc<App>) {
        if let Some(desk) = &mut self.desk {
            desk.leave(app);
        }
        self.leave_tab(app);
        self.shown = None;
        self.setup = None;
    }

    fn entries(&self) -> Vec<Entry> {
        TABS.iter().flat_map(|(tab, _)| entries_of(*tab)).collect()
    }
}

impl VigilPage {
    fn leave_tab(&mut self, app: &App) {
        self.lock.leave(app);
        self.alerts.leave();
        self.camera.leave();
    }

    fn try_it(&mut self, app: &Arc<App>, desk: &Desk, alarm: bool) {
        // Only ever with the real settings.
        if !app.separate {
            let home = desk.home.clone();
            self.trying.start(app, move || try_out(&home, alarm));
        }
    }

    fn set_up(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        ui.add_space(4.0);
        hint(
            ui,
            "Vigil locks this PC without stopping it. The screens go black and the keyboard and mouse stop working, but \
             everything that's running carries on. When you're back, type your PIN and press Enter.",
        );
        section(ui, "Choose how you unlock", "There's no way to recover it. If you forget it, your Windows password still gets you in.");
        if let Some(saved) = self.first.take() {
            match saved {
                Ok(session) => {
                    desk.take_session(app, session);
                    (self.setup, self.open) = (None, true);
                    let keys = &desk.config.hotkey;
                    app.show(Tone::Good, AREA, format!("Vigil is ready. Lock with {keys}, or try it first."));
                    ui.ctx().request_repaint();
                    return;
                }
                Err(problem) => {
                    if let Some(form) = &mut self.setup {
                        form.problem = Some(problem);
                    }
                }
            }
        }
        let busy = self.first.running();
        let form = self.setup.get_or_insert_with(|| SecretForm::new(Credential::Pin));
        if let Chosen::Secret(kind, secret) = form.ui(ui, true, "Set up Vigil", false, busy) {
            let (home, keyboard) = (desk.home.clone(), soltex_vigil::current_keyboard());
            self.first.start(app, move || {
                let mut session = SettingsSession::open(&home);
                session.change_secret(kind, &secret, Some(keyboard))?;
                session.change(|config| config.onboarded = true)?;
                Ok(session)
            });
        }
    }

    fn ask(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk) {
        ui.add_space(4.0);
        let state = app.vigil_state();
        let keys = desk.config.hotkey.as_str();
        let mut about = if app.separate || state.hotkey_taken {
            "Everything that's running carries on while the PC is locked.".to_owned()
        } else {
            format!("{keys} locks this PC. Everything that's running carries on.")
        };
        if let Some(more) = state.describe() {
            about.push_str(&format!(" {more}."));
        }
        hint(ui, &about);
        ui.add_space(8.0);
        match self.gate.ui(ui, app, desk) {
            Opened::No => return,
            Opened::WithPin => {}
            Opened::WithWindows => {
                self.tab = Tab::Lock;
                self.lock.new_secret(desk);
            }
        }
        self.gate = Gate::default();
        self.open = true;
        ui.ctx().request_repaint();
    }

    fn tabs(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        let ctx = ui.ctx().clone();
        for (tab, _) in TABS {
            if entries_of(tab).iter().any(|entry| entry.anchor.as_deref().is_some_and(|anchor| is_revealing(&ctx, anchor))) {
                self.tab = tab;
            }
        }
        if tabs(ui, &mut self.tab, &TABS) {
            desk.leave(app);
            self.leave_tab(app);
        }
        if self.shown != Some(self.tab) {
            self.shown = Some(self.tab);
            if self.tab == Tab::Camera {
                self.camera.opened(app, desk);
            }
        }
        let trying = self.trying.running();
        match self.tab {
            Tab::Lock => {
                if self.lock.ui(ui, app, desk, &self.facts) {
                    self.facts = app.vigil_facts();
                }
            }
            Tab::Alarm => {
                if self.alarm.ui(ui, app, desk, &self.facts, trying) {
                    desk.save(app);
                    self.try_it(app, desk, true);
                }
            }
            Tab::Alerts => self.alerts.ui(ui, app, desk),
            Tab::Camera => self.camera.ui(ui, app, desk),
            Tab::Screens => self.screens.ui(ui, app, desk, &self.facts),
        }
    }
}

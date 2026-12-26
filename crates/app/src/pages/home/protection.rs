//! Whether this PC is protected and up to date. Soltex only reads this; Windows Security and Windows Update change it.

use std::sync::Arc;

use egui::Ui;
use soltex_customize::PolicyFinding;
use soltex_system::{Cancel, Error, ProtectionState, updates_text};
use soltex_ui::{Button, Palette, Row, Tone, expander, hint, icon, icon_button};

use crate::app::App;
use crate::job::Job;
use crate::system;

pub const TITLE: &str = "Protection and updates";
const UPDATE: &str = "Windows Update";

#[derive(Default)]
pub struct Protection {
    policies: Vec<PolicyFinding>,
    details_open: bool,
    updating: Job<Result<String, Error>>,
    looking: Job<Result<Vec<String>, Error>>,
    /// What Windows Update answered. Asked once while the app runs, and again when the person wants it.
    updates: Option<Result<Vec<String>, String>>,
}

impl Protection {
    /// Home was opened, or came back to the front.
    pub fn opened(&mut self, app: &Arc<App>) {
        self.policies = app.protection_policies();
        if let Some(security) = app.security() {
            security.refresh_protection_if_stale();
            if self.updates.is_none() && !self.looking.running() {
                self.look(app);
            }
        }
    }

    fn look(&mut self, app: &Arc<App>) {
        self.looking.start(app, soltex_system::check_for_updates);
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        if let Some(result) = self.looking.take() {
            self.updates = Some(result.map_err(|error| error.to_string()));
        }
        if let Some(result) = self.updating.take() {
            match result {
                Ok(done) => app.show(Tone::Good, "Protection", done),
                Err(error) => app.show(Tone::Warn, "Protection", error.to_string()),
            }
        }
        self.status(ui, app);
        self.windows_update(ui, app);
    }

    fn status(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let p = Palette::of(ui);
        let now = app.protection();
        let report = now.report(self.policies.iter().any(|policy| policy.feature.starts_with("Cloud")));
        let quiet = report.issues.is_empty() && self.policies.is_empty();
        let color = match report.state {
            ProtectionState::Checking => p.muted,
            ProtectionState::Protected if quiet => p.good,
            ProtectionState::Protected | ProtectionState::Unavailable => p.warn,
            ProtectionState::AtRisk => p.bad,
        };
        let row = Row::new(report.headline).anchor("Protection").icon(icon::SHIELD).tint(color).hint(&report.detail);
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::new("Windows Security").name("Open Windows Security").show(ui).clicked() && !system::open("windowsdefender:") {
                app.show(Tone::Warn, "Protection", "Windows Security could not be opened.");
            }
            ui.add_enabled_ui(!now.checking, |ui| {
                if icon_button(ui, icon::REFRESH, "Check protection again").clicked()
                    && let Some(security) = app.security()
                {
                    security.refresh_protection();
                }
            });
            if report.offer_update {
                let busy = self.updating.running();
                let text = if busy { "Updating\u{2026}" } else { "Update" };
                if Button::new(text).primary().enabled(!busy).name("Update security intelligence").show(ui).clicked()
                    && let Some(security) = app.security()
                {
                    self.updating.start(app, move || security.update_definitions(&Cancel::new()));
                }
            }
        });
        if quiet {
            return;
        }
        let count = report.issues.len() + self.policies.len();
        let title = format!("{count} {} could protect you better", if count == 1 { "thing" } else { "things" });
        let names = report.issues.iter().map(|issue| issue.title).chain(self.policies.iter().map(|policy| policy.feature));
        let names = names.collect::<Vec<_>>().join(" \u{B7} ");
        let mut open = self.details_open;
        let body = |ui: &mut Ui| {
            for issue in &report.issues {
                Row::new(issue.title).hint(issue.detail).show(ui, |_| {});
            }
            for policy in &self.policies {
                Row::new(policy.feature).hint(policy.effect).status(p.warn, "Turned off by a policy on this PC").show(ui, |_| {});
            }
            ui.add_space(10.0);
            hint(ui, &now.technical(system::when));
            ui.add_space(10.0);
        };
        expander(ui, &title, &names, &mut open, |_| {}, body);
        self.details_open = open;
    }

    fn windows_update(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let p = Palette::of(ui);
        let busy = self.looking.running();
        let (text, color) = match &self.updates {
            _ if busy => ("Checking for updates\u{2026}".to_owned(), p.muted),
            Some(Ok(waiting)) => (updates_text(waiting), if waiting.is_empty() { p.good } else { p.accent }),
            Some(Err(problem)) => (problem.clone(), p.warn),
            None => ("Not checked yet".to_owned(), p.muted),
        };
        Row::new(UPDATE).icon(icon::DOWNLOAD).tint(color).hint(&text).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::new("Open").name("Open Windows Update").show(ui).clicked() && !system::open("ms-settings:windowsupdate") {
                app.show(Tone::Warn, UPDATE, "Windows Update could not be opened.");
            }
            ui.add_enabled_ui(!busy, |ui| {
                if icon_button(ui, icon::REFRESH, "Check for updates again").clicked() {
                    self.look(app);
                }
            });
        });
    }
}

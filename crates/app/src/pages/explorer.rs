//! Some changes show only once File Explorer starts again. One reminder for every page, with the button to do it.

use std::sync::Arc;

use egui::Ui;
use soltex_customize::RESTART_FAILED;
use soltex_ui::{Button, Tone, notice};

use crate::app::App;
use crate::job::Job;

#[derive(Default)]
pub struct ExplorerReminder {
    restart: Job<Option<bool>>,
}

impl ExplorerReminder {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        if self.restart.take() == Some(Some(false)) {
            app.show(Tone::Bad, "File Explorer", RESTART_FAILED);
        }
        if !app.explorer.pending() && !app.explorer.restarting() {
            return;
        }
        let busy = app.explorer.restarting();
        let text = if busy {
            "Restarting File Explorer\u{2026}"
        } else {
            "Some changes show after File Explorer restarts. Its open windows close."
        };
        notice(ui, Tone::Info, text, |ui| {
            if Button::new("Restart File Explorer").enabled(!busy).show(ui).clicked() {
                let reminder = Arc::clone(&app.explorer);
                self.restart.start(app, move || reminder.restart());
            }
        });
        ui.add_space(6.0);
    }
}

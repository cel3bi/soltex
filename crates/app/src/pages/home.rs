//! Home: how this PC is doing, and the one-click clean-up.

use std::sync::Arc;

use egui::Ui;
use soltex_customize::windows_description;
use soltex_ui::{hint, page, section};

use super::Page;
use super::dewindows::DeWindows;
use super::explorer::ExplorerReminder;
use crate::app::App;
use crate::search::Entry;
use crate::settings::Destination;

#[derive(Default)]
pub struct HomePage {
    windows: Option<String>,
    focused: bool,
    last_seen: u64,
    explorer: ExplorerReminder,
    dewindows: DeWindows,
}

impl Page for HomePage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::MyPc
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        // Not drawn in the last frame: the page was just opened.
        let frame = ui.ctx().cumulative_frame_nr();
        let focused = ui.input(|input| input.focused);
        if self.last_seen == 0 || frame > self.last_seen + 1 || (focused && !self.focused) {
            self.dewindows.refresh(app);
        }
        (self.last_seen, self.focused) = (frame, focused);

        page(
            ui,
            "Home",
            false,
            |_| {},
            |ui| {
                hint(ui, self.windows.get_or_insert_with(windows_description));
                ui.add_space(6.0);
                self.explorer.ui(ui, app);
                section(ui, "A quieter Windows", "");
                self.dewindows.ui(ui, app);
            },
        );
    }

    fn entries(&self) -> Vec<Entry> {
        let page = Destination::MyPc;
        vec![
            Entry::new(page, "De-Windows", "Home", "debloat declutter ads bloat telemetry calm quiet recommended one click"),
            Entry::new(
                page,
                "Full De-Windows",
                "Home",
                "debloat administrator telemetry services copilot recall onedrive edge remove apps uninstall bloatware updates restart",
            ),
        ]
    }
}

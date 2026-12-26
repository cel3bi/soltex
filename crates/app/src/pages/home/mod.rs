//! Home: how this PC is doing, whether it is protected and up to date, and the one-click clean-up.

mod facts;
mod protection;
mod readings;

use std::sync::Arc;

use egui::Ui;
use soltex_ui::{hint, page, section};

use super::Page;
use super::dewindows::DeWindows;
use super::explorer::ExplorerReminder;
use crate::app::App;
use crate::search::Entry;
use crate::settings::Destination;

#[derive(Default)]
pub struct HomePage {
    /// On screen and in front since the last drawing.
    focused: bool,
    shown: bool,
    readings: readings::Performance,
    protection: protection::Protection,
    explorer: ExplorerReminder,
    dewindows: DeWindows,
    facts: facts::Facts,
}

impl Page for HomePage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::MyPc
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        let focused = ui.input(|input| input.focused);
        if !self.shown || (focused && !self.focused) {
            self.dewindows.refresh(app);
            self.protection.opened(app);
        }
        (self.shown, self.focused) = (true, focused);

        page(
            ui,
            "Home",
            false,
            |_| {},
            |ui| {
                hint(ui, self.facts.windows(app));
                ui.add_space(6.0);
                self.explorer.ui(ui, app);
                self.readings.ui(ui, app);
                section(ui, protection::TITLE, "");
                self.protection.ui(ui, app);
                section(ui, "A quieter Windows", "");
                self.dewindows.ui(ui, app);
                section(ui, facts::TITLE, "");
                self.facts.ui(ui, app);
            },
        );
    }

    fn hidden(&mut self, _: &Arc<App>) {
        self.shown = false;
        self.readings.stop();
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
            Entry::new(page, "Protection and antivirus", "Home", "defender security virus smartscreen firewall malware threat")
                .at(protection::TITLE),
            Entry::new(page, "Windows Update", "Home", "updates waiting pending patches"),
            Entry::new(page, readings::BUSIEST, "Home", "processes slow running apps task manager cpu"),
            Entry::new(page, "Processor, memory, storage and network", "Home", "cpu ram disk space speed usage monitor")
                .at(readings::BUSIEST),
            Entry::new(page, "This PC: Windows version and hardware", "Home", "build edition computer name specs processor uptime")
                .at(facts::TITLE),
        ]
    }
}

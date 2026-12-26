//! Tools: shortcuts that work in every app, renaming many files, startup apps, file safety and remote help, one tab each.

mod remote;
mod rename;
mod safety;
mod shortcuts;
mod startup;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use egui::Ui;
use soltex_ui::{is_revealing, page, revealed, tabs};

use super::Page;
use crate::app::App;
use crate::search::Entry;
use crate::settings::Destination;

const RENAME: &str = "Rename many files";
const STARTUP: &str = "Startup apps";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Shortcuts,
    Rename,
    Startup,
    Safety,
    Remote,
}

const TABS: [(Tab, &str); 5] = [
    (Tab::Shortcuts, "Shortcuts"),
    (Tab::Rename, "Rename"),
    (Tab::Startup, STARTUP),
    (Tab::Safety, "File safety"),
    (Tab::Remote, "Remote help"),
];

#[derive(Default)]
pub struct ToolsPage {
    tab: Tab,
    /// The tab that was drawn last, to notice when another one opens.
    shown: Option<Tab>,
    focused: bool,
    rename: rename::RenameTab,
    startup: startup::StartupTab,
    safety: safety::SafetyTab,
    remote: remote::RemoteTab,
}

impl Page for ToolsPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::Tools
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        let ctx = ui.ctx().clone();
        let wanted = |anchors: &[&str]| anchors.iter().any(|anchor| is_revealing(&ctx, anchor));
        if wanted(&shortcuts::ANCHORS) {
            self.tab = Tab::Shortcuts;
        } else if wanted(&safety::ANCHORS) {
            self.tab = Tab::Safety;
        } else if wanted(&remote::ANCHORS) {
            self.tab = Tab::Remote;
        } else if revealed(&ctx, RENAME) {
            self.tab = Tab::Rename;
        } else if revealed(&ctx, STARTUP) {
            self.tab = Tab::Startup;
        }
        page(
            ui,
            "Tools",
            false,
            |_| {},
            |ui| {
                tabs(ui, &mut self.tab, &TABS);
                let focused = ui.input(|input| input.focused);
                // Other apps change what these tabs show, so they look again when the person comes back.
                let opened = self.shown != Some(self.tab) || (focused && !self.focused);
                (self.shown, self.focused) = (Some(self.tab), focused);
                match self.tab {
                    Tab::Shortcuts => shortcuts::ui(ui, app),
                    Tab::Rename => self.rename.ui(ui, app),
                    Tab::Startup => self.startup.ui(ui, app, opened),
                    Tab::Safety => self.safety.ui(ui, app, opened),
                    Tab::Remote => self.remote.ui(ui, app),
                }
            },
        );
    }

    fn hidden(&mut self, _: &Arc<App>) {
        self.shown = None;
    }

    fn entries(&self) -> Vec<Entry> {
        let page = Destination::Tools;
        let mut entries = shortcuts::entries();
        entries.extend(safety::entries());
        entries.extend(remote::entries());
        entries.push(Entry::new(page, RENAME, "Tools, Rename", "batch bulk rename files folders find replace regex powerrename"));
        entries.push(Entry::new(page, STARTUP, "Tools, Startup apps", "start at sign-in boot autostart login programs slow startup"));
        entries
    }
}

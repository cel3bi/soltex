//! The pages.

mod audio;
mod cooling;
mod desktop;
mod dewindows;
mod explorer;
mod extras;
mod history;
mod home;
mod settings;
mod setup;
mod taskbar;
#[cfg(test)]
mod tests;
mod tools;
mod vigil;
mod windows;

use std::sync::Arc;

use egui::Ui;

use crate::app::App;
use crate::search::Entry;
use crate::settings::Destination;

pub use dewindows::Administrator;

pub trait Page {
    /// True when this draws `page`. One page can draw several.
    fn handles(&self, page: Destination) -> bool;
    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, page: Destination);
    /// Another page was opened, or the window is minimized: stop what only the picture needs.
    fn hidden(&mut self, _: &Arc<App>) {}
    /// What search can find here.
    fn entries(&self) -> Vec<Entry>;
}

pub fn all(app: &Arc<App>) -> Vec<Box<dyn Page>> {
    vec![
        Box::new(home::HomePage::default()),
        Box::new(windows::WindowsPage::default()),
        Box::new(audio::AudioPage::default()),
        Box::new(cooling::CoolingPage::default()),
        Box::new(vigil::VigilPage::default()),
        Box::new(tools::ToolsPage::default()),
        Box::new(history::HistoryPage::default()),
        Box::new(settings::SettingsPage::new(app)),
    ]
}

//! "Your setup" in Settings: everything Soltex has set, saved to a file or taken over from one.

use std::path::PathBuf;
use std::sync::Arc;

use egui::Ui;
use soltex_tools::{BEFORE_IMPORT_SUFFIX, SETUP_FILE_NAME, Setup, SetupImport};
use soltex_ui::{Button, Row, Tone, ask, confirm, section};

use crate::app::App;
use crate::dialogs::{Ask, Choose};
use crate::job::Job;

pub const TITLE: &str = "Export or import";
const AREA: &str = "Your setup";
const KINDS: &[(&str, &str)] = &[("Setup", "*.json")];

type Finished = (Tone, String);

#[derive(Default)]
pub struct SetupPanel {
    to: Job<Vec<PathBuf>>,
    from: Job<Vec<PathBuf>>,
    work: Job<Finished>,
    reading: Job<Result<SetupImport, String>>,
    /// The setup that was read, until the person has answered.
    import: Option<SetupImport>,
    /// The first question was answered; the one about other computers is open.
    asked: bool,
}

impl SetupPanel {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>) {
        self.results(app);
        let busy = self.work.running() || self.reading.running() || self.to.running() || self.from.running();
        section(ui, AREA, "");
        let row = Row::new(TITLE).hint("Soltex's settings and the Windows options it set, for another PC or to come back to.").last();
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::new("Import\u{2026}").enabled(!busy).name("Import a setup").show(ui).clicked() {
                app.ask_for_files(&mut self.from, Ask { title: "Import a setup", choose: Choose::File, kinds: KINDS });
            }
            if Button::new("Export\u{2026}").enabled(!busy).name("Export your setup").show(ui).clicked() {
                app.ask_for_files(&mut self.to, Ask { title: "Export your setup", choose: Choose::Save(SETUP_FILE_NAME), kinds: KINDS });
            }
        });
        self.questions(ui, app);
    }

    fn results(&mut self, app: &Arc<App>) {
        if let Some((tone, text)) = self.work.take() {
            app.show(tone, AREA, text);
        }
        match self.reading.take() {
            Some(Ok(import)) => (self.import, self.asked) = (Some(import), false),
            Some(Err(problem)) => app.show(Tone::Warn, AREA, problem),
            None => {}
        }
        if let Some(path) = self.from.take().and_then(|files| files.into_iter().next()) {
            self.reading.start(app, move || SetupImport::open(&path));
        }
        if let Some(path) = self.to.take().and_then(|files| files.into_iter().next()) {
            let theirs = Arc::clone(app);
            self.work.start(app, move || {
                let Some(changes) = theirs.changes() else { return (Tone::Warn, "The setup could not be saved right now.".to_owned()) };
                let system = theirs.system_changes().and_then(|system| system.inspector().ok());
                match Setup::capture(&theirs.settings.all(), changes, system.as_ref()).save(&path) {
                    Ok(text) => (Tone::Good, text),
                    Err(problem) => (Tone::Warn, problem),
                }
            });
        }
    }

    fn questions(&mut self, ui: &Ui, app: &Arc<App>) {
        let Some(import) = &self.import else { return };
        let elsewhere = import.elsewhere_question();
        if !self.asked {
            match confirm(ui.ctx(), "Import this setup?", &import.question(), "Import", false) {
                None => {}
                Some(false) => self.import = None,
                Some(true) if elsewhere.is_some() => self.asked = true,
                Some(true) => self.take_over(app, false),
            }
        } else if let Some(question) = elsewhere
            && let Some(keep) = ask(ui.ctx(), "Keep locations on other computers?", &question, "Keep them", "Remove them", true)
        {
            self.take_over(app, keep);
        }
    }

    fn take_over(&mut self, app: &Arc<App>, keep_elsewhere: bool) {
        let Some(import) = self.import.take() else { return };
        let theirs = Arc::clone(app);
        self.work.start(app, move || {
            let kept = theirs.settings.keep_copy(BEFORE_IMPORT_SUFFIX);
            let replaced = kept.and_then(|copy| {
                theirs.settings.replace(import.settings(&theirs.settings.all(), keep_elsewhere))?;
                Ok(copy)
            });
            let copy = match replaced {
                Ok(copy) => copy,
                Err(error) => return (Tone::Warn, format!("Nothing was imported. The settings could not be saved: {error}")),
            };
            theirs.follow_settings();
            let results = theirs.changes().map(|changes| changes.apply_choices(import.windows_choices())).unwrap_or_default();
            theirs.windows_changed();
            let tone = if results.iter().any(soltex_customize::ChangeResult::failed) { Tone::Warn } else { Tone::Good };
            (tone, import.finished_message(&results, copy.as_deref()))
        });
    }
}

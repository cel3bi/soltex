//! Checking files with Microsoft Defender, the folder that is checked by itself, and what is in quarantine. One thing at
//! a time; stopping only ends the waiting.

use std::path::PathBuf;
use std::sync::Arc;

use egui::Ui;
use soltex_system::{Cancel, DefenderEvent, Error, FileCheck, ItemId, QuarantineEntry, Security};
use soltex_ui::{Button, Row, Tone, confirm, expander, hint, icon, icon_button, notice, section};

use crate::app::App;
use crate::dialogs::{Ask, Choose};
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;
use crate::system;

const QUICK: &str = "Quick scan";
const FOLDER: &str = "Scan a folder";
const FILE: &str = "Check a file";
const IMPORTS: &str = "Folder that checks what you put in it";
const QUARANTINE: &str = "Quarantine";
const EVENTS: &str = "Recent Microsoft Defender events";
pub const ANCHORS: [&str; 6] = [QUICK, FOLDER, FILE, IMPORTS, QUARANTINE, EVENTS];

/// How a task ended.
enum Done {
    Said(Result<String, Error>),
    /// The file may be a threat: ask what to do with it.
    Threat(FileCheck),
}

/// A question that is open, with what a yes does.
enum Question {
    Threat(FileCheck),
    Restore(QuarantineEntry),
    Delete(QuarantineEntry),
}

#[derive(Default)]
pub struct SafetyTab {
    work: Job<Done>,
    cancel: Cancel,
    /// What is going on, or what came of it.
    said: Option<(Tone, String)>,
    file: Job<Vec<PathBuf>>,
    folder: Job<Vec<PathBuf>>,
    question: Option<Question>,
    listing: Job<Result<Vec<QuarantineEntry>, Error>>,
    quarantined: Option<Result<Vec<QuarantineEntry>, String>>,
    events_open: bool,
    reading: Job<Result<Vec<DefenderEvent>, Error>>,
    events: Option<Result<Vec<DefenderEvent>, String>>,
}

impl SafetyTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, opened: bool) {
        let Some(security) = app.security() else {
            ui.add_space(12.0);
            hint(ui, "File checks aren't available right now.");
            return;
        };
        if opened {
            self.list(app, &security);
        }
        self.results(app, &security);
        self.checks(ui, app, &security);
        self.imports(ui, app, &security);
        self.quarantine(ui);
        self.events(ui, app, &security);
        self.ask(ui, app, &security);
    }

    fn list(&mut self, app: &App, security: &Arc<Security>) {
        let security = Arc::clone(security);
        self.listing.start(app, move || security.quarantined());
    }

    fn start(&mut self, app: &App, says: String, work: impl FnOnce(&Cancel) -> Done + Send + 'static) {
        self.cancel = Cancel::new();
        self.said = Some((Tone::Info, says));
        let cancel = self.cancel.clone();
        self.work.start(app, move || work(&cancel));
    }

    fn results(&mut self, app: &Arc<App>, security: &Arc<Security>) {
        if let Some(list) = self.listing.take() {
            self.quarantined = Some(list.map_err(|error| error.to_string()));
        }
        if let Some(events) = self.reading.take() {
            self.events = Some(events.map_err(|error| error.to_string()));
        }
        let was_running = self.work.running();
        match self.work.take() {
            Some(Done::Said(Ok(text))) => self.said = Some((Tone::Good, text)),
            Some(Done::Said(Err(Error::Stopped))) => self.said = Some((Tone::Info, Error::Stopped.to_string())),
            Some(Done::Said(Err(error))) => {
                app.log(Tone::Warn, "File safety", error.to_string());
                self.said = Some((Tone::Warn, error.to_string()));
            }
            Some(Done::Threat(check)) => {
                self.said = Some((Tone::Bad, format!("{}: {}", check.name(), check.detail)));
                self.question = Some(Question::Threat(check));
            }
            None if was_running && !self.work.running() => self.said = Some((Tone::Bad, "Something went wrong.".to_owned())),
            None => {}
        }
        if was_running && !self.work.running() {
            self.list(app, security);
        }
        if let Some(folder) = self.folder.take().and_then(|folder| folder.into_iter().next()) {
            let security = Arc::clone(security);
            self.start(app, format!("Scanning {}\u{2026}", folder.display()), move |cancel| {
                Done::Said(security.scan_folder(&folder, cancel))
            });
        }
        if let Some(file) = self.file.take().and_then(|file| file.into_iter().next()) {
            let security = Arc::clone(security);
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            self.start(app, format!("Checking {name}\u{2026}"), move |cancel| match security.check_file(&file, cancel) {
                Ok(check) if check.should_block() => Done::Threat(check),
                Ok(check) => Done::Said(security.finish_check(&check, cancel)),
                Err(error) => Done::Said(Err(error)),
            });
        }
    }

    fn checks(&mut self, ui: &mut Ui, app: &Arc<App>, security: &Arc<Security>) {
        let busy = self.work.running() || self.file.running() || self.folder.running();
        section(ui, "Microsoft Defender", "");
        if let Some((tone, text)) = &self.said {
            let running = self.work.running();
            let cancel = &self.cancel;
            let mut close = false;
            notice(ui, *tone, text, |ui| {
                if running {
                    ui.add(egui::Spinner::new().size(16.0));
                    if Button::new("Stop waiting").show(ui).clicked() {
                        cancel.cancel();
                    }
                } else {
                    close = icon_button(ui, icon::CLOSE, "Close").clicked();
                }
            });
            if close {
                self.said = None;
            }
        }
        Row::new(QUICK).hint("Looks where threats usually hide. A few minutes.").show(ui, |ui| {
            if Button::new("Start").enabled(!busy).name("Start a quick scan").show(ui).clicked() {
                let security = Arc::clone(security);
                self.start(app, "Quick scan running\u{2026}".to_owned(), move |cancel| Done::Said(security.quick_scan(cancel)));
            }
        });
        Row::new(FOLDER).show(ui, |ui| {
            if Button::new("Choose\u{2026}").enabled(!busy).name("Choose a folder to scan").show(ui).clicked() {
                app.ask_for_files(&mut self.folder, Ask { title: "Choose a folder to scan", choose: Choose::Folder, kinds: &[] });
            }
        });
        Row::new(FILE).hint("Checks its signature and contents before you open it.").last().show(ui, |ui| {
            if Button::new("Choose\u{2026}").enabled(!busy).name("Choose a file to check").show(ui).clicked() {
                app.ask_for_files(&mut self.file, Ask { title: "Choose a file to check", choose: Choose::File, kinds: &[] });
            }
        });
    }

    fn imports(&self, ui: &mut Ui, app: &Arc<App>, security: &Arc<Security>) {
        section(ui, "Downloads you don't trust", "");
        Row::new(IMPORTS).hint("Threats go straight to quarantine.").last().show(ui, |ui| {
            if Button::new("Open folder").name("Open the checked folder").show(ui).clicked() {
                let opened = security.imports_folder().map(|folder| system::open(&folder.display().to_string()));
                match opened {
                    Ok(true) => {}
                    Ok(false) => app.show(Tone::Warn, "File safety", "The folder could not be opened."),
                    Err(error) => app.show(Tone::Warn, "File safety", error.to_string()),
                }
            }
        });
    }

    fn quarantine(&mut self, ui: &mut Ui) {
        section(ui, QUARANTINE, "");
        let entries = match &self.quarantined {
            Some(Ok(entries)) if !entries.is_empty() => entries,
            Some(Err(problem)) => return notice(ui, Tone::Warn, problem, |_| {}),
            nothing => {
                hint(ui, if nothing.is_some() { "Nothing is in quarantine." } else { "Looking\u{2026}" });
                return;
            }
        };
        let busy = self.work.running();
        for (index, entry) in entries.iter().enumerate() {
            let name = entry.name();
            let about = format!("{} \u{B7} {}", entry.detection, system::when(entry.at));
            let place = entry.original_path.display().to_string();
            let row = Row::new(&name).icon(icon::SHIELD).hint(&about).anchor(&place);
            let row = if index + 1 == entries.len() { row.last() } else { row };
            let asked = row.show(ui, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    let delete = icon_button(ui, icon::DELETE, &format!("Delete {name} for good")).clicked();
                    let restore = Button::new("Restore").name(&format!("Restore {name}")).show(ui).clicked();
                    match (delete, restore) {
                        (true, _) => Some(Question::Delete(entry.clone())),
                        (_, true) => Some(Question::Restore(entry.clone())),
                        _ => None,
                    }
                })
                .inner
            });
            if asked.is_some() {
                self.question = asked;
            }
        }
    }

    fn events(&mut self, ui: &mut Ui, app: &Arc<App>, security: &Arc<Security>) {
        ui.add_space(20.0);
        let mut open = self.events_open || soltex_ui::is_revealing(ui.ctx(), EVENTS);
        if open && self.events.is_none() && !self.reading.running() {
            let security = Arc::clone(security);
            self.reading.start(app, move || security.recent_events());
        }
        expander(
            ui,
            EVENTS,
            "The last seven days",
            &mut open,
            |_| {},
            |ui| {
                ui.add_space(8.0);
                match &self.events {
                    None => _ = hint(ui, "Reading Microsoft Defender's log\u{2026}"),
                    Some(Err(problem)) => _ = hint(ui, problem),
                    Some(Ok(events)) if events.is_empty() => _ = hint(ui, "Nothing happened in the last seven days."),
                    Some(Ok(events)) => {
                        for (index, event) in events.iter().enumerate() {
                            let times = if event.count > 1 { format!(" ({} times)", event.count) } else { String::new() };
                            let title = format!("{}{times}", event.title);
                            let about = format!("{} \u{B7} {}", system::when(event.at), event.detail);
                            let row = Row::new(&title).hint(about.trim_end_matches(" \u{B7} "));
                            let row = if index + 1 == events.len() { row.last() } else { row };
                            // The same thing can happen twice.
                            ui.push_id(index, |ui| row.show(ui, |_| {}));
                        }
                    }
                }
                ui.add_space(8.0);
            },
        );
        if !open {
            // Read again the next time.
            self.events = None;
        }
        self.events_open = open;
    }

    fn ask(&mut self, ui: &Ui, app: &Arc<App>, security: &Arc<Security>) {
        let Some(question) = &self.question else { return };
        let (title, text, action, danger) = match question {
            Question::Threat(check) => (
                "Possible threat",
                format!("{}\n\n{}\n\nMove it to quarantine? You can restore it later.", check.name(), check.detail),
                "Move to quarantine",
                false,
            ),
            Question::Restore(entry) => (
                "Restore this file?",
                format!("Only restore {} if you are sure it is safe. It goes back to:\n{}", entry.name(), entry.original_path.display()),
                "Restore",
                true,
            ),
            Question::Delete(entry) => {
                ("Delete this file for good?", format!("{} can't be brought back afterwards.", entry.name()), "Delete", true)
            }
        };
        let Some(yes) = confirm(ui.ctx(), title, &text, action, danger) else { return };
        let Some(question) = self.question.take() else { return };
        let security = Arc::clone(security);
        let id = |entry: &QuarantineEntry| -> ItemId { entry.id.clone() };
        match question {
            Question::Threat(check) if yes => self.start(app, format!("Moving {} to quarantine\u{2026}", check.name()), move |cancel| {
                Done::Said(security.quarantine(&check, cancel))
            }),
            // Left where it is; Defender still looks at it.
            Question::Threat(check) => {
                self.start(app, format!("Scanning {}\u{2026}", check.name()), move |cancel| {
                    Done::Said(security.finish_check(&check, cancel))
                });
            }
            Question::Restore(entry) if yes => {
                let id = id(&entry);
                self.start(app, format!("Restoring {}\u{2026}", entry.name()), move |_| Done::Said(security.restore(&id)));
            }
            Question::Delete(entry) if yes => {
                let id = id(&entry);
                self.start(app, format!("Deleting {}\u{2026}", entry.name()), move |_| Done::Said(security.delete(&id)));
            }
            Question::Restore(_) | Question::Delete(_) => {}
        }
    }
}

pub fn entries() -> Vec<Entry> {
    [
        (QUICK, "virus malware antivirus defender check pc"),
        (FOLDER, "virus malware antivirus defender custom scan"),
        (FILE, "virus malware signature safe download open"),
        (IMPORTS, "protected imports untrusted downloads"),
        (QUARANTINE, "restore file delete threat blocked"),
        (EVENTS, "log history protection threats found"),
    ]
    .map(|(title, words)| Entry::new(Destination::Tools, title, "Tools, File safety", words))
    .into()
}

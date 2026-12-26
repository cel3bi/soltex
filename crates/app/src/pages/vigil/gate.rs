//! The PIN: asked for before the settings open, and choosing a new one.

use std::sync::Arc;
use std::time::Duration;

use egui::text_edit::TextEditState;
use egui::{Id, Key, Ui};
use soltex_ui::{Button, Palette, Row, Tone, hint, link, notice, secret_field, segmented};
use soltex_vigil::config::Credential;
use soltex_vigil::{GateAnswer, MIN_PASSWORD, MIN_PIN, Proof, SettingsGate, WindowsProof, problem};

use super::desk::Desk;
use crate::app::App;
use crate::job::Job;

const FIELD: f32 = 200.0;

/// Something secret being typed. Nothing of it stays behind.
#[derive(Default)]
struct Secret {
    text: String,
    field: Option<Id>,
}

impl Secret {
    fn show(&mut self, ui: &mut Ui, name: &str, hint: &str, focus: bool) -> bool {
        let field = secret_field(ui, name, &mut self.text, hint, FIELD);
        self.field = Some(field.id);
        if focus {
            field.request_focus();
            ui.ctx().request_repaint();
        }
        field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter))
    }

    fn clear(&mut self, ui: &Ui) {
        self.text.clear();
        // The box also remembers what to undo.
        if let Some(field) = self.field {
            ui.ctx().data_mut(|data| data.remove::<TextEditState>(field));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    No,
    WithPin,
    /// They forgot it, and proved who they are by signing in to Windows: offer a new one.
    WithWindows,
}

/// Asks for the PIN.
#[derive(Default)]
pub struct Gate {
    secret: Secret,
    checking: Job<GateAnswer>,
    problem: Option<String>,
    forgot: bool,
    proof: Option<WindowsProof>,
    drawn: bool,
}

impl Gate {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk) -> Opened {
        let word = desk.secret_word();
        let gate = SettingsGate::new(&desk.home);
        let mut again = false;
        match self.checking.take() {
            Some(GateAnswer::Open) => {
                self.secret.clear(ui);
                return Opened::WithPin;
            }
            Some(GateAnswer::Wrong(_)) => {
                self.secret.clear(ui);
                self.problem = Some(format!("Wrong {word}."));
                again = true;
            }
            Some(GateAnswer::Unreadable) => {
                self.problem = Some(format!("Vigil can't read the {word} it saved. Use \"Forgot it?\" to set a new one."));
            }
            Some(GateAnswer::TooSoon(_)) | None => {}
        }
        if let Some(proof) = &mut self.proof {
            match proof.look() {
                Proof::Owner => {
                    self.proof = None;
                    return Opened::WithWindows;
                }
                Proof::DidNotLock => {
                    self.proof = None;
                    self.problem = Some("Windows didn't lock.".to_owned());
                }
                Proof::Waiting => ui.ctx().request_repaint_after(Duration::from_millis(250)),
            }
        }

        let wait = gate.wait();
        let waits = (!wait.is_zero()).then(|| {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            format!("Too many wrong tries. Try again in {} s.", wait.as_secs_f32().ceil())
        });
        let checking = self.checking.running();
        let p = Palette::of(ui);
        let (title, about) = (format!("Enter your {word}"), "To change Vigil's settings.");
        let status = waits.as_deref().or(self.problem.as_deref()).unwrap_or("");
        let row = Row::new(&title).hint(about).status(p.bad, status);
        let mut open = false;
        ui.add_enabled_ui(waits.is_none() && !checking, |ui| {
            row.show(ui, |ui| {
                open = Button::new(if checking { "Checking" } else { "Open" }).primary().name("Open Vigil's settings").show(ui).clicked();
                open |= self.secret.show(ui, &title, "", !self.drawn || again);
            });
        });
        self.drawn = true;
        if open && !self.secret.text.is_empty() {
            self.problem = None;
            let (config, secret) = (desk.config.clone(), std::mem::take(&mut self.secret.text));
            self.secret.clear(ui);
            self.checking.start(app, move || gate.check(&config, &secret));
        }
        ui.add_space(10.0);
        if self.forgot {
            self.ask_windows(ui, app, desk);
        } else if link(ui, "Forgot it?").clicked() {
            self.forgot = true;
        }
        Opened::No
    }

    fn ask_windows(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &Desk) {
        if app.separate {
            hint(ui, "Not available while running with a separate profile folder.");
            return;
        }
        let word = desk.secret_word();
        let text = format!("Windows locks now. Once you've signed in again, Vigil's settings open and you can choose a new {word}.");
        notice(ui, Tone::Info, &text, |ui| {
            if Button::new("Lock Windows").enabled(self.proof.is_none()).show(ui).clicked() {
                self.problem = None;
                self.proof = Some(SettingsGate::new(&desk.home).ask_windows());
            }
            if Button::new("Cancel").quiet().show(ui).clicked() {
                (self.forgot, self.proof) = (false, None);
            }
        });
    }
}

pub enum Chosen {
    Nothing,
    Secret(Credential, String),
    Cancelled,
}

/// Choosing a PIN or password, typed twice.
pub struct SecretForm {
    kind: Credential,
    first: Secret,
    again: Secret,
    /// What's wrong with it.
    pub problem: Option<String>,
    focus: bool,
}

impl SecretForm {
    pub fn new(kind: Credential) -> Self {
        Self { kind, first: Secret::default(), again: Secret::default(), problem: None, focus: true }
    }

    /// `either`: they can pick between a PIN and a password.
    pub fn ui(&mut self, ui: &mut Ui, either: bool, save: &str, cancel: bool, busy: bool) -> Chosen {
        let mut chosen = Chosen::Nothing;
        let pin = self.kind == Credential::Pin;
        ui.add_enabled_ui(!busy, |ui| {
            if either {
                Row::new("Unlock with").show(ui, |ui| {
                    let mut kind = self.kind;
                    let choices = [(Credential::Pin, "PIN"), (Credential::Password, "Password")];
                    if segmented(ui, "Unlock with", &mut kind, &choices).changed() {
                        self.first.clear(ui);
                        self.again.clear(ui);
                        (self.kind, self.problem, self.focus) = (kind, None, true);
                    }
                });
            }
            let about = if pin { format!("{MIN_PIN} digits or more.") } else { format!("{MIN_PASSWORD} characters or more.") };
            let name = if pin { "New PIN" } else { "New password" };
            let focus = std::mem::take(&mut self.focus);
            Row::new(name).hint(&about).show(ui, |ui| self.first.show(ui, name, "", focus));
            let p = Palette::of(ui);
            let row = Row::new("The same again").status(p.bad, self.problem.as_deref().unwrap_or("")).last();
            let entered = row.show(ui, |ui| self.again.show(ui, "The same again", "", false));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let words = if busy { "Saving" } else { save };
                if (Button::new(words).primary().show(ui).clicked() || entered) && self.check(ui) {
                    let secret = std::mem::take(&mut self.first.text);
                    self.clear(ui);
                    chosen = Chosen::Secret(self.kind, secret);
                }
                if cancel && Button::new("Cancel").quiet().show(ui).clicked() {
                    self.clear(ui);
                    chosen = Chosen::Cancelled;
                }
            });
        });
        ui.add_space(10.0);
        chosen
    }

    fn check(&mut self, ui: &Ui) -> bool {
        self.problem = problem(self.kind, &self.first.text);
        if self.problem.is_none() && self.first.text != self.again.text {
            self.problem = Some("The two don't match.".to_owned());
            self.again.clear(ui);
        }
        self.problem.is_none()
    }

    fn clear(&mut self, ui: &Ui) {
        self.first.clear(ui);
        self.again.clear(ui);
    }
}

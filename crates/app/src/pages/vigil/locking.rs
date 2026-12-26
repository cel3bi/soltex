//! The Lock tab: when it locks, what unlocks it, and what wrong tries lead to.

use std::sync::Arc;

use egui::{Key, Ui};
use soltex_ui::{Button, Palette, Row, Tone, hint, inset, link, notice, section, select};
use soltex_vigil::config::{ATTEMPTS, COUNTDOWN, Credential, ExpiryAction, SettingsGroup, TriggerAction};
use soltex_vigil::{Hotkey, SettingsSession, set_desktop_shortcut, set_locks_at_sign_in};

use super::desk::Desk;
use super::gate::{Chosen, SecretForm};
use super::rows::{Range, time};
use super::{Tab, entry};
use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::vigil::{AREA, Facts};

const KEYS: &str = "Keys that lock";
const BY_ITSELF: &str = "Lock by itself";
const SHORTCUT: &str = "Desktop shortcut that locks";
const AT_SIGN_IN: &str = "Lock when I sign in to Windows";
const AWAKE: &str = "Keep the PC awake";
const REMOTE: &str = "Let RustDesk in while it's locked";
const SECRET: &str = "What unlocks it";
const NO_ENTER: &str = "Unlock without Enter";
const HIDE: &str = "Hide what's typed";
const SECOND: &str = "A second PIN";
const TRIES: &str = "Wrong tries before the alarm";
const COUNT: &str = "Countdown";
const ZERO: &str = "When the countdown ends";
const USB: &str = "Something is plugged in to USB";
const CHARGER: &str = "The charger is pulled out";
const PROTECTS: &str = "What it protects against";

pub fn entries() -> Vec<Entry> {
    vec![
        entry(Tab::Lock, KEYS, "hotkey shortcut lock ctrl alt l"),
        entry(Tab::Lock, BY_ITSELF, "auto lock idle minutes away walk"),
        entry(Tab::Lock, SHORTCUT, "icon button click"),
        entry(Tab::Lock, AT_SIGN_IN, "startup start login boot"),
        entry(Tab::Lock, AWAKE, "sleep screen off"),
        entry(Tab::Lock, REMOTE, "remote desktop phone"),
        entry(Tab::Lock, SECRET, "change pin password code"),
        entry(Tab::Lock, NO_ENTER, "pin quick"),
        entry(Tab::Lock, HIDE, "dots pin typing"),
        entry(Tab::Lock, SECOND, "another password duress guest"),
        entry(Tab::Lock, TRIES, "attempts guess alarm"),
        entry(Tab::Lock, COUNT, "alarm seconds"),
        entry(Tab::Lock, ZERO, "shut down sign out expiry"),
        entry(Tab::Lock, USB, "trigger drive phone alarm"),
        entry(Tab::Lock, CHARGER, "trigger laptop unplug steal alarm"),
    ]
}

/// The PIN being changed, or the second one.
struct Changing {
    form: SecretForm,
    second: bool,
}

#[derive(Default)]
pub struct LockTab {
    changing: Option<Changing>,
    saving: Job<Result<SettingsSession, String>>,
    /// Waiting for the keys that will lock.
    pressing: bool,
    keys_problem: Option<&'static str>,
    resets: bool,
}

impl LockTab {
    /// Opens with the form for a new PIN.
    pub fn new_secret(&mut self, desk: &Desk) {
        self.changing = Some(Changing { form: SecretForm::new(desk.config.credential), second: false });
    }

    pub fn leave(&mut self, app: &App) {
        self.changing = None;
        self.pressing = false;
        app.rest_vigil_keys(false);
    }

    /// Returns true when what this PC does has changed, and has to be read again.
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) -> bool {
        self.finish(app, desk);
        if app.vigil_state().elsewhere {
            ui.add_space(8.0);
            let text =
                "The separate Vigil app is running and does the locking, with these same settings. Once you quit it, Soltex takes over.";
            notice(ui, Tone::Info, text, |_| {});
        }
        if facts.no_password {
            ui.add_space(8.0);
            let text = "Your Windows account has no password, so anyone can get past Vigil with Ctrl+Alt+Del.";
            notice(ui, Tone::Warn, text, |ui| {
                if Button::new("Add a Windows password").show(ui).clicked() {
                    crate::system::open("ms-settings:signinoptions");
                }
            });
        }
        let changed = self.when(ui, app, desk, facts);
        self.unlocking(ui, app, desk, facts);
        self.wrong(ui, app, desk, facts);
        section(ui, PROTECTS, "");
        hint(ui, "People near this PC who could see your screens or use your keyboard and mouse. What's running keeps running.");
        ui.add_space(6.0);
        hint(ui, "It doesn't stop anyone who restarts the PC, takes its drives out, or knows your Windows password.");
        ui.add_space(6.0);
        let word = desk.secret_word();
        hint(ui, &format!("If you forget your {word}, press Ctrl+Alt+Del and sign in with your Windows password. That always works."));
        changed
    }

    fn finish(&mut self, app: &Arc<App>, desk: &mut Desk) {
        match self.saving.take() {
            Some(Ok(session)) => {
                self.changing = None;
                desk.take_session(app, session);
            }
            Some(Err(problem)) => {
                if let Some(changing) = &mut self.changing {
                    changing.form.problem = Some(problem);
                }
            }
            None => {}
        }
    }

    fn when(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) -> bool {
        section(ui, "When it locks", "");
        self.keys(ui, app, desk);
        let mut changed = false;
        let mut on = facts.shortcut;
        ui.add_enabled_ui(!app.separate, |ui| {
            if Row::new(SHORTCUT).switch(ui, &mut on) {
                if let Err(problem) = set_desktop_shortcut(&desk.home, on) {
                    app.show(Tone::Warn, AREA, problem);
                }
                changed = true;
            }
        });
        let now = desk.config.auto_lock_minutes;
        let mut minutes = vec![0, 1, 2, 3, 5, 10, 15, 30, 60, 120, 240];
        if !minutes.contains(&now) {
            minutes.push(now);
            minutes.sort_unstable();
        }
        let words = |minutes: i32| match minutes {
            0 => "Never".to_owned(),
            1 => "After 1 minute".to_owned(),
            60 => "After 1 hour".to_owned(),
            hours if hours > 60 && hours % 60 == 0 => format!("After {} hours", hours / 60),
            minutes => format!("After {minutes} minutes"),
        };
        let choices: Vec<(i32, String)> = minutes.into_iter().map(|minutes| (minutes, words(minutes))).collect();
        let mut chosen = now;
        let row = Row::new(BY_ITSELF).hint("When nobody has touched the PC for a while. Not during a game, a film or a presentation.");
        if row.show(ui, |ui| select(ui, BY_ITSELF, &mut chosen, &choices, 170.0).changed()) {
            desk.set(BY_ITSELF, move |config| config.auto_lock_minutes = chosen);
        }
        let mut on = facts.at_sign_in;
        ui.add_enabled_ui(!app.separate, |ui| {
            if Row::new(AT_SIGN_IN).switch(ui, &mut on) {
                if let Err(problem) = set_locks_at_sign_in(&desk.home, on) {
                    app.show(Tone::Warn, AREA, problem);
                }
                changed = true;
            }
        });
        let row = Row::new(AWAKE).hint("It and its screens don't go to sleep while locked.");
        desk.switch(ui, row, AWAKE, |c| c.keep_awake, |c, on| c.keep_awake = on);
        let row = Row::new(REMOTE).hint("You can use the PC from afar. So can anyone else with your RustDesk password.").last();
        desk.switch(ui, row, REMOTE, |c| c.remote_control, |c, on| c.remote_control = on);
        changed
    }

    fn keys(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        if self.pressing {
            self.listen(ui, desk);
            // Someone who has gone to another window isn't choosing keys any more, and may need the ones they have.
            self.pressing &= ui.input(|input| input.focused);
        }
        app.rest_vigil_keys(self.pressing);
        let state = app.vigil_state();
        let p = Palette::of(ui);
        let (color, status) = match self.keys_problem {
            Some(problem) => (p.bad, problem),
            None if state.hotkey_taken => (p.warn, "Another app uses these keys. Pick others."),
            None => (p.muted, ""),
        };
        let about = if self.pressing { "Press the keys now. Esc cancels." } else { "They work in every app." };
        let words = if self.pressing { "Press keys\u{2026}".to_owned() } else { desk.config.hotkey.clone() };
        Row::new(KEYS).hint(about).status(color, status).show(ui, |ui| {
            let button = Button::new(&words).name("Change the keys that lock").min_width(130.0).show(ui);
            if button.clicked() {
                self.pressing = !self.pressing;
                self.keys_problem = None;
            }
        });
    }

    fn listen(&mut self, ui: &Ui, desk: &mut Desk) {
        let pressed = ui.input_mut(|input| {
            let found = input.events.iter().find_map(|event| match event {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            });
            // They are for this, not for the button or a shortcut of the window.
            input.events.retain(|event| !matches!(event, egui::Event::Key { .. } | egui::Event::Text(_)));
            found
        });
        let Some((key, held)) = pressed else { return };
        if key == Key::Escape {
            self.pressing = false;
            return;
        }
        let code = match key.name().as_bytes() {
            [letter @ (b'A'..=b'Z' | b'0'..=b'9')] => *letter,
            [b'F', number @ ..] => std::str::from_utf8(number).ok().and_then(|n| n.parse::<u8>().ok()).map_or(0, |n| 0x6F + n),
            _ => 0,
        };
        match Hotkey::new(held.ctrl, held.alt, held.shift, code) {
            Ok(keys) => {
                let keys = keys.to_string();
                self.pressing = false;
                self.keys_problem = None;
                desk.set(KEYS, move |config| config.hotkey.clone_from(&keys));
            }
            Err(problem) => self.keys_problem = Some(problem),
        }
    }

    fn unlocking(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) {
        section(ui, "Unlocking", "");
        let word = desk.secret_word();
        let pin = desk.config.credential == Credential::Pin;
        let shared = pin && facts.signs_in;
        let about = if shared {
            format!("Your {word}. It also signs you in to Windows, so change it in the Vigil app: that keeps both the same.")
        } else {
            format!("Your {word}.")
        };
        let saving = self.saving.running();
        let changing = self.changing.as_ref().map(|changing| changing.second);
        Row::new(SECRET).hint(&about).show(ui, |ui| {
            let button = Button::new("Change").name("Change what unlocks it").enabled(changing != Some(false) && !saving && !shared);
            if button.show(ui).clicked() {
                self.new_secret(desk);
            }
        });
        if changing == Some(false) {
            self.form(ui, app, desk);
        }
        if pin {
            let row = Row::new(NO_ENTER).hint("As soon as the last digit is typed.");
            desk.switch(ui, row, NO_ENTER, |c| c.auto_unlock, |c, on| c.auto_unlock = on);
        }
        let row = Row::new(HIDE).hint("Not even dots, so nobody can count them.");
        desk.switch(ui, row, HIDE, |c| c.hide_typing, |c, on| c.hide_typing = on);
        let has_second = desk.config.second_pin.is_some();
        let title = if pin { SECOND } else { "A second password" };
        let about = "For someone you trust, or if someone makes you unlock it. It unlocks as usual, and quietly tells you.";
        let mut remove = false;
        Row::new(title).anchor(SECOND).hint(about).last().show(ui, |ui| {
            if has_second {
                remove = Button::new("Remove").name("Remove the second one").enabled(!saving).show(ui).clicked();
            } else if Button::new("Add").name("Add a second one").enabled(changing != Some(true) && !saving).show(ui).clicked() {
                self.changing = Some(Changing { form: SecretForm::new(desk.config.credential), second: true });
            }
        });
        if changing == Some(true) {
            self.form(ui, app, desk);
        }
        if remove {
            self.save_with(app, desk, |session| session.change_second(None));
        }
    }

    fn form(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        let busy = self.saving.running();
        let Some(Changing { form, second }) = &mut self.changing else { return };
        let second = *second;
        let chosen = inset(ui, |ui| {
            let chosen = form.ui(ui, !second, "Save", true, busy);
            if !second {
                hint(ui, "There's no way to recover it. If you forget it, your Windows password still gets you in.");
                ui.add_space(10.0);
            }
            chosen
        });
        match chosen {
            Chosen::Secret(_, secret) if second => self.save_with(app, desk, move |session| session.change_second(Some(&secret))),
            Chosen::Secret(kind, secret) => {
                let keyboard = soltex_vigil::current_keyboard();
                self.save_with(app, desk, move |session| session.change_secret(kind, &secret, Some(keyboard)));
            }
            Chosen::Cancelled => self.changing = None,
            Chosen::Nothing => {}
        }
    }

    fn save_with(
        &mut self,
        app: &Arc<App>,
        desk: &mut Desk,
        change: impl FnOnce(&mut SettingsSession) -> Result<(), String> + Send + 'static,
    ) {
        desk.save(app);
        let home = desk.home.clone();
        self.saving.start(app, move || {
            let mut session = SettingsSession::open(&home);
            change(&mut session).map(|()| session)
        });
    }

    fn wrong(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) {
        section(ui, "If someone tries to get in", "");
        const NTH: [&str; 10] = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
        let nth = NTH[(desk.config.attempts - 1).clamp(0, 9) as usize];
        let about = format!("The {nth} wrong try starts the alarm and a countdown.");
        let whole = |value: f32| format!("{value:.0}");
        let range = Range { range: ATTEMPTS.0 as f32..=ATTEMPTS.1 as f32, step: 1.0, reading: whole };
        desk.slide(ui, Row::new(TRIES).hint(&about), TRIES, range, |c| c.attempts, |c, value| c.attempts = value);
        let range = Range { range: COUNTDOWN.0 as f32..=COUNTDOWN.1 as f32, step: 10.0, reading: time };
        let row = Row::new(COUNT).hint("How long there is to get it right after all.");
        desk.slide(ui, row, COUNT, range, |c| c.countdown_seconds, |c, value| c.countdown_seconds = value);
        let about = match desk.config.expiry {
            ExpiryAction::KeepAlarm => "The alarm goes on until it's unlocked.",
            ExpiryAction::LockWindows => "Your Windows password is needed too. Nothing closes.",
            ExpiryAction::SignOut | ExpiryAction::ShutDown => "Apps close without saving.",
        };
        let choices = [
            (ExpiryAction::KeepAlarm, "Keep the alarm going"),
            (ExpiryAction::LockWindows, "Lock Windows"),
            (ExpiryAction::SignOut, "Sign out of Windows"),
            (ExpiryAction::ShutDown, "Shut down the PC"),
        ];
        desk.choose(ui, Row::new(ZERO).hint(about), (ZERO, 200.0), &choices, |c| c.expiry, |c, choice| c.expiry = choice);
        let choices = [(TriggerAction::Nothing, "Nothing"), (TriggerAction::Alert, "Tell me"), (TriggerAction::Alarm, "Sound the alarm")];
        let row = Row::new(USB).hint("A drive, a phone, anything, while it's locked.");
        let row = if facts.battery { row } else { row.last() };
        desk.choose(ui, row, (USB, 200.0), &choices, |c| c.on_usb, |c, choice| c.on_usb = choice);
        if facts.battery {
            let row = Row::new(CHARGER).hint("So it's harder to walk off with.").last();
            desk.choose(ui, row, (CHARGER, 200.0), &choices, |c| c.on_unplugged, |c, choice| c.on_unplugged = choice);
        }
        ui.add_space(8.0);
        if link(ui, "Put these back to how they came").clicked() {
            self.resets = true;
        }
        if self.resets {
            let text = "This resets wrong tries, the countdown and how unlocking works. What you type to unlock stays.";
            if let Some(yes) = soltex_ui::confirm(ui.ctx(), "Put these back?", text, "Put back", false) {
                self.resets = false;
                if yes {
                    desk.set("reset", |config| config.reset(SettingsGroup::Security));
                    desk.save(app);
                }
            }
        }
    }
}

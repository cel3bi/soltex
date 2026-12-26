//! The settings as they are on disk, and the one way windows change them: each change is saved at once.

use crate::config::{Credential, VigilConfig};
use crate::home::Home;

const NOT_SAVED: &str = "Couldn't save that. Try again.";

pub struct SettingsSession {
    home: Home,
    config: VigilConfig,
    draft: bool,
}

impl SettingsSession {
    /// The settings as they are now.
    pub fn open(home: &Home) -> Self {
        Self { home: home.clone(), config: home.load(), draft: false }
    }

    /// The guided setup's: changed, but not saved until [`Self::finish`].
    pub fn draft(home: &Home) -> Self {
        Self { draft: true, ..Self::open(home) }
    }

    pub fn config(&self) -> &VigilConfig {
        &self.config
    }

    pub fn is_draft(&self) -> bool {
        self.draft
    }

    /// Makes a change and saves it. When it can't be saved nothing has changed, and the error says so.
    pub fn change(&mut self, edit: impl FnOnce(&mut VigilConfig)) -> Result<(), String> {
        self.try_change(|config, _| {
            edit(config);
            Ok(())
        })
    }

    /// Takes a new PIN or password and saves it. Slow: call from a worker thread. `keyboard` is the layout it was typed with
    /// ([`crate::current_keyboard`]).
    pub fn change_secret(&mut self, kind: Credential, secret: &str, keyboard: Option<String>) -> Result<(), String> {
        self.try_change(|config, home| config.set_secret(home, kind, secret, keyboard))?;
        self.home.log(if kind == Credential::Pin { "PIN changed." } else { "Password changed." });
        Ok(())
    }

    /// Takes a second PIN or password, or none, and saves it. Slow: call from a worker thread.
    pub fn change_second(&mut self, secret: Option<&str>) -> Result<(), String> {
        self.try_change(|config, home| config.set_second(home, secret))
    }

    /// Saves a draft, setup and all.
    pub fn finish(&mut self) -> Result<(), String> {
        self.draft = false;
        let result = self.save(self.config.clone());
        self.draft = result.is_err();
        result
    }

    /// Picks up anything another part of Vigil has saved. True when the PIN or password had changed.
    pub fn refresh(&mut self) -> bool {
        if self.draft {
            return false;
        }
        let now = self.home.latest(&self.config);
        let changed = now.pin != self.config.pin || now.credential != self.config.credential;
        self.config = now;
        changed
    }

    fn try_change(&mut self, edit: impl FnOnce(&mut VigilConfig, &Home) -> Result<(), String>) -> Result<(), String> {
        // From the disk, not from memory: another process may have changed the PIN since.
        let mut next = if self.draft { self.config.clone() } else { self.home.latest(&self.config) };
        edit(&mut next, &self.home)?;
        if self.draft {
            next.normalize();
            self.config = next;
            return Ok(());
        }
        self.save(next)
    }

    fn save(&mut self, mut next: VigilConfig) -> Result<(), String> {
        self.home.save(&mut next).map_err(|error| {
            self.home.log(format!("Settings not saved: {error}"));
            NOT_SAVED.to_owned()
        })?;
        self.config = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use crate::secret::PinCheck;

    #[test]
    fn a_change_is_saved_at_once_and_keeps_what_others_saved() {
        let home = Scratch::new();
        let (mut one, mut two) = (SettingsSession::open(&home), SettingsSession::open(&home));
        one.change_secret(Credential::Pin, "246810", None).unwrap();
        two.change(|config| config.show_clock = false).unwrap();
        assert!(two.config().has_pin());
        assert!(!one.refresh()); // the same PIN still
        assert!(!one.config().show_clock);
        two.change_secret(Credential::Pin, "135799", None).unwrap();
        assert!(one.refresh());
        assert_eq!(one.config().check_pin(&home, "135799"), PinCheck::Correct);
        assert_eq!(one.change_second(Some("135799")).unwrap_err(), "That's your first one. Pick another.");
        assert!(one.config().second_pin.is_none());
        assert!(home.log_text().contains("PIN changed.") && !home.log_text().contains("246810"));
    }

    #[test]
    fn a_draft_is_saved_when_it_is_finished() {
        let home = Scratch::new();
        let mut setup = SettingsSession::draft(&home);
        setup.change(|config| config.attempts = 99).unwrap();
        setup.change_secret(Credential::Pin, "246810", None).unwrap();
        assert_eq!(setup.config().attempts, 10);
        assert!(!home.config_file().exists() && !setup.refresh());
        setup.change(|config| config.onboarded = true).unwrap();
        setup.finish().unwrap();
        assert!(!setup.is_draft() && home.load().onboarded && home.load().has_pin());
    }

    #[test]
    fn a_change_that_can_not_be_saved_is_not_made() {
        let home = Scratch::new();
        let mut session = SettingsSession::open(&home);
        std::fs::create_dir_all(home.config_file().join("in the way")).unwrap();
        assert_eq!(session.change(|config| config.attempts = 1).unwrap_err(), NOT_SAVED);
        assert_eq!(session.config().attempts, 3);
    }
}

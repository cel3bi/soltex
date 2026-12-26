//! The PIN or password: what's allowed, how it's kept, and the one check everything uses.

use soltex_win::dpapi;

use crate::config::{Credential, PinRecord, VigilConfig};
use crate::crypto;
use crate::home::Home;

pub const MIN_PIN: usize = 6;
pub const MAX_PIN: usize = 32;
pub const MIN_PASSWORD: usize = 8;
pub const MAX_PASSWORD: usize = 64;
const ITERATIONS: u32 = 600_000;
const PIN_PURPOSE: &[u8] = b"Vigil.pin.v1";
const ALERT_PURPOSE: &[u8] = b"Vigil.alert.v1";
const BOT_PURPOSE: &[u8] = b"Vigil.bot.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinCheck {
    Correct,
    Wrong,
    /// The stored PIN couldn't be read. Never counts as a wrong PIN.
    Unavailable,
}

/// What's wrong with a new PIN or password, in words for the person typing it.
pub fn problem(kind: Credential, text: &str) -> Option<String> {
    let letters: Vec<char> = text.chars().collect();
    let different = || letters.iter().collect::<std::collections::HashSet<_>>().len();
    let plain = |text: &str| Some(text.to_owned());
    if kind == Credential::Pin {
        return if letters.iter().any(|letter| !letter.is_ascii_digit()) {
            plain("A PIN is digits only.")
        } else if letters.len() < MIN_PIN {
            Some(format!("Use at least {MIN_PIN} digits."))
        } else if letters.len() > MAX_PIN {
            Some(format!("Use at most {MAX_PIN} digits."))
        } else if different() == 1 {
            plain("Don't use the same digit all the way through.")
        } else if is_run(text.as_bytes()) {
            plain("Don't use digits in a row, like 123456.")
        } else {
            None
        };
    }
    if letters.len() < MIN_PASSWORD {
        Some(format!("Use at least {MIN_PASSWORD} characters."))
    } else if letters.len() > MAX_PASSWORD {
        Some(format!("Use at most {MAX_PASSWORD} characters."))
    } else if text.trim() != text {
        plain("Don't start or end with a space.")
    } else if letters.iter().any(|letter| letter.is_control() || letter.len_utf16() > 1) {
        plain("Use letters, numbers, spaces and ordinary symbols.")
    } else if different() < 3 {
        plain("Use more than a couple of different characters.")
    } else if !crate::typist::can_type(text) {
        plain("Use characters your keyboard types with a single key press.")
    } else {
        None
    }
}

fn is_run(digits: &[u8]) -> bool {
    let step = i16::from(digits[1]) - i16::from(digits[0]);
    step.abs() == 1 && digits.windows(2).all(|pair| i16::from(pair[1]) - i16::from(pair[0]) == step)
}

/// Salted, slow hash, sealed for this user. The PIN itself is never written anywhere.
pub(crate) fn hash(home: &Home, secret: &str) -> Result<PinRecord, String> {
    let mut salt = [0; 16];
    let mut key = [0; 32];
    crypto::random(&mut salt).and_then(|()| crypto::pbkdf2(secret.as_bytes(), &salt, ITERATIONS, &mut key)).map_err(|error| {
        home.log(format!("PIN not hashed: {error}"));
        "Windows couldn't protect that. Try again.".to_owned()
    })?;
    let (hash, sealed) = match dpapi::protect(&key, PIN_PURPOSE) {
        Ok(blob) => (crypto::to_base64(&blob), true),
        Err(error) => {
            home.log(format!("DPAPI unavailable, PIN hash stored unsealed: {error}"));
            (crypto::to_base64(&key), false)
        }
    };
    crypto::wipe(&mut key);
    Ok(PinRecord { algorithm: "PBKDF2-SHA256".into(), iterations: ITERATIONS as i32, salt: crypto::to_base64(&salt), hash, sealed })
}

impl PinRecord {
    /// The salt and the hash, or why they can't be read.
    fn open(&self) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
        let salt = crypto::from_base64(&self.salt).filter(|salt| salt.len() >= 8).ok_or("damaged salt")?;
        let stored = crypto::from_base64(&self.hash).ok_or("damaged hash")?;
        let hash =
            if self.sealed { dpapi::unprotect(&stored, PIN_PURPOSE).map_err(|_| "sealed for someone else, or damaged")? } else { stored };
        if hash.len() != 32 || self.iterations <= 0 {
            return Err("damaged");
        }
        Ok((salt, hash))
    }

    /// Slow on purpose.
    pub(crate) fn check(&self, home: &Home, secret: &str) -> PinCheck {
        if secret.is_empty() {
            return PinCheck::Wrong;
        }
        let (salt, mut expected) = match self.open() {
            Ok(parts) => parts,
            Err(why) => {
                home.log(format!("Stored PIN unreadable: {why}"));
                return PinCheck::Unavailable;
            }
        };
        let mut actual = [0; 32];
        let worked = crypto::pbkdf2(secret.as_bytes(), &salt, self.iterations as u32, &mut actual).is_ok();
        let right = crypto::same(&actual, &expected);
        crypto::wipe(&mut actual);
        crypto::wipe(&mut expected);
        match (worked, right) {
            (false, _) => PinCheck::Unavailable,
            (true, true) => PinCheck::Correct,
            (true, false) => PinCheck::Wrong,
        }
    }
}

impl VigilConfig {
    /// Takes a new PIN or password. Doesn't save. Slow: call from a worker thread.
    ///
    /// `keyboard` is the layout it was typed with; `None`: the one in use now.
    pub fn set_secret(&mut self, home: &Home, kind: Credential, secret: &str, keyboard: Option<String>) -> Result<(), String> {
        let pin = hash(home, secret)?;
        self.keyboard = (kind == Credential::Password).then(|| keyboard.unwrap_or_else(crate::typist::current_keyboard));
        self.pin = Some(pin);
        if kind != self.credential {
            // The lock takes one kind or the other.
            self.second_pin = None;
            self.second_length = 0;
        }
        self.credential = kind;
        self.secret_length = if kind == Credential::Pin { secret.len() as i32 } else { 0 };
        Ok(())
    }

    /// Takes a second PIN or password, or none. Doesn't save. Slow: call from a worker thread.
    pub fn set_second(&mut self, home: &Home, secret: Option<&str>) -> Result<(), String> {
        let Some(secret) = secret else {
            self.second_pin = None;
            self.second_length = 0;
            return Ok(());
        };
        if self.check_pin(home, secret) == PinCheck::Correct {
            return Err("That's your first one. Pick another.".into());
        }
        self.second_pin = Some(hash(home, secret)?);
        self.second_length = if self.credential == Credential::Pin { secret.len() as i32 } else { 0 };
        Ok(())
    }

    /// Is this the PIN or password? The one check everything uses. Slow: call from a worker thread.
    pub fn check_pin(&self, home: &Home, secret: &str) -> PinCheck {
        match &self.pin {
            _ if secret.is_empty() => PinCheck::Wrong,
            Some(pin) if self.has_pin() => pin.check(home, secret),
            _ => PinCheck::Unavailable,
        }
    }

    /// Can the lock check a PIN at all? Asked before every lock: locking with an unreadable PIN strands the owner.
    pub fn pin_readable(&self, home: &Home) -> bool {
        let Some(pin) = self.pin.as_ref().filter(|_| self.has_pin()) else { return false };
        match pin.open() {
            Ok((_, mut hash)) => {
                crypto::wipe(&mut hash);
                true
            }
            Err(why) => {
                home.log(format!("Stored PIN unreadable: {why}"));
                false
            }
        }
    }

    /// The alert link, if there is one and it can be read.
    pub fn alert_url(&self) -> Option<String> {
        open_text(self.alert_sealed.as_deref()?, ALERT_PURPOSE)
    }

    /// Takes a new alert link, or none.
    pub fn set_alert_url(&mut self, url: Option<&str>) -> Result<(), String> {
        self.alert_sealed = seal_text(url, ALERT_PURPOSE)?;
        Ok(())
    }

    pub fn bot_token(&self) -> Option<String> {
        open_text(self.bot_sealed.as_deref()?, BOT_PURPOSE)
    }

    pub fn set_bot(&mut self, token: Option<&str>, app: Option<&str>) -> Result<(), String> {
        self.bot_sealed = seal_text(token, BOT_PURPOSE)?;
        self.bot_app = app.filter(|_| self.bot_sealed.is_some()).map(str::to_owned);
        Ok(())
    }
}

fn seal_text(text: Option<&str>, purpose: &[u8]) -> Result<Option<String>, String> {
    let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else { return Ok(None) };
    dpapi::protect(text.as_bytes(), purpose)
        .map(|blob| Some(crypto::to_base64(&blob)))
        .map_err(|_| "Windows couldn't protect that. Try again.".into())
}

fn open_text(sealed: &str, purpose: &[u8]) -> Option<String> {
    String::from_utf8(dpapi::unprotect(&crypto::from_base64(sealed)?, purpose).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn pins() {
        for fine in ["246810", "90210734"] {
            assert_eq!(problem(Credential::Pin, fine), None);
        }
        for bad in ["12345", "", "123456", "987654", "777777", "12a456", "١٢٣٤٥٦", "123456789012345678901234567890123"] {
            assert!(problem(Credential::Pin, bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn passwords() {
        for fine in ["correct horse", "Tr0ub4dor&3", "12345678"] {
            assert_eq!(problem(Credential::Password, fine), None, "{fine}");
        }
        for bad in ["short", " leading space", "trailing ", "aaaaaaaa", "tab\there!", "emoji 😀😀😀", "日本語のパスワード"] {
            assert!(problem(Credential::Password, bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn the_right_one_opens_and_only_the_right_one() {
        let home = Scratch::new();
        for (kind, secret) in [(Credential::Pin, "246810"), (Credential::Password, "correct horse")] {
            let mut config = VigilConfig::default();
            config.set_secret(&home, kind, secret, None).unwrap();
            assert_eq!((config.credential, config.keyboard.is_some()), (kind, kind == Credential::Password));
            assert!(config.pin_readable(&home));
            assert_eq!(config.check_pin(&home, secret), PinCheck::Correct);
            for wrong in ["", &format!("{secret}1"), &secret[..secret.len() - 1], &(secret.to_uppercase() + "x"), "000000"] {
                assert_eq!(config.check_pin(&home, wrong), PinCheck::Wrong);
            }
        }
    }

    #[test]
    fn a_second_one_has_to_be_different() {
        let home = Scratch::new();
        let mut config = VigilConfig::default();
        config.set_secret(&home, Credential::Pin, "246810", None).unwrap();
        assert_eq!(config.secret_length, 6);
        assert!(config.set_second(&home, Some("246810")).is_err());
        assert_eq!(config.second_pin, None);
        config.set_second(&home, Some("135799")).unwrap();
        assert_eq!(config.second_pin.as_ref().unwrap().check(&home, "135799"), PinCheck::Correct);
        config.set_secret(&home, Credential::Pin, "864200", None).unwrap();
        assert!(config.second_pin.is_some()); // a new PIN keeps it
        config.set_secret(&home, Credential::Password, "Correct horse 9!", None).unwrap();
        assert_eq!((&config.second_pin, config.second_length, config.secret_length), (&None, 0, 0));
        config.set_second(&home, None).unwrap();
    }

    #[test]
    fn a_pin_unlocks_without_enter_only_if_nothing_would_be_cut_off() {
        let home = Scratch::new();
        let mut config = VigilConfig { auto_unlock: true, ..Default::default() };
        assert_eq!(config.unlocks_at(), 0);
        config.set_secret(&home, Credential::Pin, "24681012", None).unwrap();
        assert_eq!(config.unlocks_at(), 8);
        config.set_second(&home, Some("135799")).unwrap();
        assert_eq!(config.unlocks_at(), 8);
        config.set_second(&home, Some("1357991357")).unwrap();
        assert_eq!(config.unlocks_at(), 0);
        config.set_second(&home, None).unwrap();
        assert_eq!(config.unlocks_at(), 8);
        config.auto_unlock = false;
        assert_eq!(config.unlocks_at(), 0);
    }

    #[test]
    fn a_password_minds_capitals() {
        let home = Scratch::new();
        assert_eq!(hash(&home, "Correct horse").unwrap().check(&home, "correct horse"), PinCheck::Wrong);
    }

    #[test]
    fn nothing_readable_is_saved() {
        let home = Scratch::new();
        let mut config = VigilConfig::default();
        config.set_secret(&home, Credential::Password, "plainly visible", None).unwrap();
        config.set_alert_url(Some(" https://example.com/hook/secret-part ")).unwrap();
        config.set_bot(Some("token-part"), Some("123")).unwrap();
        home.save(&mut config).unwrap();
        let file = std::fs::read_to_string(home.config_file()).unwrap();
        for secret in ["plainly visible", "secret-part", "token-part"] {
            assert!(!file.contains(secret));
            assert!(!file.contains(&crypto::to_base64(secret.as_bytes())[..12]));
        }
        let loaded = home.load();
        assert!(loaded.pin.as_ref().unwrap().sealed);
        assert_eq!(loaded.alert_url().as_deref(), Some("https://example.com/hook/secret-part"));
        assert_eq!((loaded.bot_token().as_deref(), loaded.bot_app.as_deref()), (Some("token-part"), Some("123")));
        config.set_bot(None, Some("123")).unwrap();
        assert_eq!((&config.bot_sealed, &config.bot_app), (&None, &None));
    }

    #[test]
    fn two_hashes_of_one_pin_differ() {
        let home = Scratch::new();
        assert_ne!(hash(&home, "246810").unwrap().salt, hash(&home, "246810").unwrap().salt);
    }

    /// Wrong starts the alarm. Unreadable must not, and the lock must refuse to start with it.
    #[test]
    fn a_damaged_record_is_never_a_wrong_pin() {
        let home = Scratch::new();
        let mut whole = VigilConfig::default();
        whole.set_secret(&home, Credential::Pin, "246810", None).unwrap();
        let damages: [fn(&mut PinRecord); 6] = [
            |record| record.hash.replace_range(record.hash.len() - 8.., "AAAAAAA="),
            |record| record.hash = "not base64!".into(),
            |record| record.hash.clear(),
            |record| record.iterations = 0,
            |record| record.salt = "?".into(),
            |record| record.sealed = false,
        ];
        for (index, damage) in damages.iter().enumerate() {
            let mut config = whole.clone();
            damage(config.pin.as_mut().unwrap());
            assert!(!config.pin_readable(&home), "{index}");
            assert_eq!(config.check_pin(&home, "246810"), PinCheck::Unavailable, "{index}");
        }
    }

    /// Made elsewhere with the same algorithm, unsealed: the numbers must keep meaning the same.
    #[test]
    fn a_record_from_before_still_opens() {
        let home = Scratch::new();
        let json = r#"{ "pin": { "alg": "PBKDF2-SHA256", "iter": 1000, "salt": "AAECAwQFBgcICQoLDA0ODw==",
            "hash": "XyTq0zrnoTEG6LQO7nmNvvHG7m41kE5Rw7jf0yp9PyQ=", "sealed": false } }"#;
        let config = VigilConfig::parse(json).unwrap();
        assert_eq!(config.check_pin(&home, "246810"), PinCheck::Correct);
        assert_eq!(config.check_pin(&home, "246811"), PinCheck::Wrong);
    }
}

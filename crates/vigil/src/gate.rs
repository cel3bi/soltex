//! Who may open the settings: whoever knows the PIN or the password, or can sign in to Windows.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::clock::utc_ticks;
use crate::config::VigilConfig;
use crate::home::Home;
use crate::power::Power;
use crate::secret::PinCheck;

/// Seconds to wait after this many wrong ones in a row.
const WAITS: [u64; 7] = [0, 0, 0, 5, 15, 30, 60];
const SECOND: u64 = 10_000_000;
/// The file counts from the year 1, and [`utc_ticks`] from 1601.
const YEAR_1601: u64 = 504_911_232_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateAnswer {
    Open,
    /// The wrong one. How long until the next try.
    Wrong(Duration),
    /// Not looked at: it's too soon.
    TooSoon(Duration),
    /// What Vigil saved can't be read, so nothing can be checked.
    Unreadable,
}

/// Asks for the PIN before the settings open. The wait after wrong ones is kept on disk, so closing the window doesn't skip it.
pub struct SettingsGate {
    home: Home,
}

impl SettingsGate {
    pub fn new(home: &Home) -> Self {
        Self { home: home.clone() }
    }

    /// How long until another try.
    pub fn wait(&self) -> Duration {
        let (count, until) = self.read();
        let (now, longest) = (utc_ticks(), WAITS[WAITS.len() - 1] * SECOND);
        let mut left = until.saturating_sub(now);
        if left > longest {
            // The PC's clock was set back. It mustn't take until then.
            self.write(count, now + longest);
            left = longest;
        }
        Duration::from_nanos(left * 100)
    }

    /// Slow: call from a worker thread.
    pub fn check(&self, config: &VigilConfig, secret: &str) -> GateAnswer {
        let wait = self.wait();
        if !wait.is_zero() {
            return GateAnswer::TooSoon(wait);
        }
        match config.check_pin(&self.home, secret) {
            PinCheck::Correct => {
                self.forgive();
                GateAnswer::Open
            }
            PinCheck::Wrong => {
                let wrong = (self.read().0 + 1).min(1000);
                self.write(wrong, utc_ticks() + WAITS[wrong.min(WAITS.len() - 1)] * SECOND);
                GateAnswer::Wrong(self.wait())
            }
            PinCheck::Unavailable => GateAnswer::Unreadable,
        }
    }

    /// They've forgotten it: locks Windows, and whoever signs in again is the owner.
    #[cfg(not(test))]
    pub fn ask_windows(&self) -> WindowsProof {
        let home = self.home.clone();
        // With another data folder it only says in its log what it would have done, and that Windows didn't lock.
        self.ask(if home.is_test() {
            Arc::new(crate::power::Harmless { home, hidden: true })
        } else {
            Arc::new(crate::power::Windows(home))
        })
    }

    fn ask(&self, power: Arc<dyn Power>) -> WindowsProof {
        power.lock_windows("forgotten PIN");
        WindowsProof { home: self.home.clone(), power, asked: Instant::now(), locked: false }
    }

    fn forgive(&self) {
        match std::fs::remove_file(self.file()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => self.home.log(format!("Settings wait: {error}")),
            _ => {}
        }
    }

    fn file(&self) -> PathBuf {
        self.home.folder().join("settings-wait.txt")
    }

    /// How many wrong ones, and until when to wait.
    fn read(&self) -> (usize, u64) {
        let text = std::fs::read_to_string(self.file()).unwrap_or_default();
        let read = text.trim().split_once(' ').and_then(|(count, until)| Some((count.parse().ok()?, until.parse::<u64>().ok()?)));
        read.map_or((0, 0), |(count, until)| (count, until.saturating_sub(YEAR_1601)))
    }

    fn write(&self, count: usize, until: u64) {
        if let Err(error) = std::fs::write(self.file(), format!("{count} {}", until + YEAR_1601)) {
            self.home.log(format!("Settings wait: {error}"));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    /// Not signed in again yet.
    Waiting,
    /// It's them: open the settings, and offer a new PIN.
    Owner,
    /// "Windows didn't lock."
    DidNotLock,
}

/// Waiting for the owner to sign in to Windows again. Ask every quarter of a second or so.
pub struct WindowsProof {
    home: Home,
    power: Arc<dyn Power>,
    asked: Instant,
    locked: bool,
}

impl WindowsProof {
    pub fn look(&mut self) -> Proof {
        match self.power.session_locked() {
            Some(true) => self.locked = true,
            Some(false) if self.locked => {
                self.home.log("Settings opened with a Windows sign-in.");
                SettingsGate::new(&self.home).forgive();
                return Proof::Owner;
            }
            _ => {}
        }
        if !self.locked && self.asked.elapsed() > Duration::from_secs(10) { Proof::DidNotLock } else { Proof::Waiting }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Credential;
    use crate::home::scratch::Scratch;
    use std::sync::Mutex;

    fn seconds(wait: Duration) -> u64 {
        wait.as_millis().div_ceil(1000) as u64
    }

    #[test]
    fn wrong_ones_cost_more_and_more_time() {
        let home = Scratch::new();
        let mut config = VigilConfig::default();
        config.set_secret(&home, Credential::Pin, "246810", None).unwrap();
        let gate = SettingsGate::new(&home);
        for _ in 0..2 {
            assert_eq!(gate.check(&config, "999999"), GateAnswer::Wrong(Duration::ZERO));
        }
        let GateAnswer::Wrong(wait) = gate.check(&config, "999999") else { panic!("it was wrong") };
        assert_eq!(seconds(wait), 5);
        // Not even the right one, nor in another window.
        assert!(matches!(SettingsGate::new(&home).check(&config, "246810"), GateAnswer::TooSoon(_)));
        gate.write(3, utc_ticks());
        assert!(matches!(gate.check(&config, "999999"), GateAnswer::Wrong(wait) if seconds(wait) == 15));
        gate.write(900, utc_ticks());
        assert!(matches!(gate.check(&config, "999999"), GateAnswer::Wrong(wait) if seconds(wait) == 60));
        gate.write(900, utc_ticks());
        assert_eq!(gate.check(&config, "246810"), GateAnswer::Open);
        assert_eq!((gate.read(), gate.wait()), ((0, 0), Duration::ZERO));
    }

    #[test]
    fn a_clock_that_was_set_back_does_not_keep_the_owner_out() {
        let home = Scratch::new();
        let gate = SettingsGate::new(&home);
        gate.write(3, utc_ticks() + 400 * 86_400 * SECOND);
        assert_eq!(seconds(gate.wait()), 60);
        assert!(gate.read().1 <= utc_ticks() + 60 * SECOND, "and it's really over by then");
        std::fs::write(gate.file(), "nonsense").unwrap();
        assert_eq!(gate.wait(), Duration::ZERO);
    }

    #[test]
    fn a_pin_that_can_not_be_read_is_not_a_wrong_one() {
        let home = Scratch::new();
        let gate = SettingsGate::new(&home);
        assert_eq!(gate.check(&VigilConfig::default(), "246810"), GateAnswer::Unreadable);
        assert_eq!(gate.read().0, 0);
    }

    struct Session(Mutex<Vec<Option<bool>>>);

    impl Power for Session {
        fn lock_windows(&self, _: &str) {}
        fn shut_down(&self, _: &str) {
            unreachable!()
        }
        fn sign_out(&self, _: &str) {
            unreachable!()
        }
        fn session_locked(&self) -> Option<bool> {
            self.0.lock().unwrap().remove(0)
        }
        fn secure_desktop(&self) -> Option<String> {
            None
        }
        fn uac_prompt(&self) -> bool {
            false
        }
        fn pointer(&self, _: bool) -> bool {
            true
        }
    }

    #[test]
    fn only_a_sign_in_after_the_lock_proves_anything() {
        let home = Scratch::new();
        let gate = SettingsGate::new(&home);
        gate.write(9, utc_ticks() + 60 * SECOND);
        let seen = vec![Some(false), None, Some(true), None, Some(true), Some(false)];
        let mut proof = gate.ask(Arc::new(Session(Mutex::new(seen))));
        for _ in 0..5 {
            assert_eq!(proof.look(), Proof::Waiting);
        }
        assert!(!gate.wait().is_zero());
        assert_eq!(proof.look(), Proof::Owner);
        assert!(gate.wait().is_zero());

        let mut proof = gate.ask(Arc::new(Session(Mutex::new(vec![Some(false)]))));
        proof.asked -= Duration::from_secs(11);
        assert_eq!(proof.look(), Proof::DidNotLock);
    }
}

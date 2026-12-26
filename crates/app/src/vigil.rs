//! Vigil inside Soltex: whose settings it uses, what it does in the background, and locking.

use std::sync::{Arc, Mutex, OnceLock};

use soltex_ui::Tone;
use soltex_vigil::{Area, Background, BackgroundState, Home, SavePlace, Voice, prepare_speech, start_lock};

use crate::app::App;
use crate::hub::lock;

pub const AREA: &str = "Vigil";

#[derive(Default)]
pub struct Vigil {
    home: OnceLock<Option<Home>>,
    background: Mutex<Option<Background>>,
    /// Held while the words of the alarm are being recorded.
    speaking: Arc<Mutex<()>>,
}

/// A monitor of this PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub id: String,
    pub name: String,
    pub area: Area,
    pub main: bool,
}

/// What this PC has, as far as Vigil's page is concerned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub screens: Vec<Screen>,
    pub battery: bool,
    /// Anyone can get past the lock with Ctrl+Alt+Del.
    pub no_password: bool,
    /// Locks when the person signs in to Windows.
    pub at_sign_in: bool,
    /// A shortcut on the desktop locks.
    pub shortcut: bool,
    /// Vigil's own sign-in to Windows is on this PC, and takes the same PIN.
    pub signs_in: bool,
}

/// What tests say this PC has, where nothing asks the real one.
#[cfg(test)]
#[derive(Default)]
pub struct MadeUp {
    pub facts: Facts,
    pub cameras: Vec<String>,
    pub voices: Vec<Voice>,
    pub places: Vec<SavePlace>,
    /// For a picture: the page looks as it does in people's own profile.
    pub posing: bool,
}

/// What the page asks slowly, on another thread. `None`: ask this PC.
#[cfg(test)]
impl App {
    pub fn made_up_cameras(&self) -> Option<Vec<String>> {
        Some(lock(&self.made_up).vigil.cameras.clone())
    }
    pub fn made_up_voices(&self) -> Option<Vec<Voice>> {
        Some(lock(&self.made_up).vigil.voices.clone())
    }
    pub fn made_up_places(&self) -> Option<Vec<SavePlace>> {
        Some(lock(&self.made_up).vigil.places.clone())
    }
}
#[cfg(not(test))]
impl App {
    pub fn made_up_cameras(&self) -> Option<Vec<String>> {
        None
    }
    pub fn made_up_voices(&self) -> Option<Vec<Voice>> {
        None
    }
    pub fn made_up_places(&self) -> Option<Vec<SavePlace>> {
        None
    }
}

impl App {
    /// Vigil's data folder. A separate profile has its own, and never sees the real PIN.
    pub fn vigil_home(&self) -> Option<&Home> {
        self.vigil.home.get_or_init(|| if self.separate { Some(Home::at(self.data.join("Vigil"))) } else { Home::real() }).as_ref()
    }

    /// The keys that lock, locking when nobody's there, and `/lock` in Discord.
    pub fn start_vigil(&self) {
        // The lock itself always uses the real PIN, so a separate profile leaves it alone.
        let Some(home) = self.vigil_home().filter(|_| !self.separate) else { return };
        match Background::start(home, self.refresher()) {
            Ok(background) => *lock(&self.vigil.background) = Some(background),
            Err(problem) => self.show(Tone::Warn, AREA, problem),
        }
    }

    pub fn stop_vigil(&self) {
        // Taken out first: ending it waits for its thread.
        let background = lock(&self.vigil.background).take();
        drop(background);
    }

    pub fn vigil_state(&self) -> BackgroundState {
        lock(&self.vigil.background).as_ref().map(Background::snapshot).unwrap_or_default()
    }

    /// Its settings were saved.
    pub fn vigil_changed(self: &Arc<Self>) {
        if let Some(background) = &*lock(&self.vigil.background) {
            background.refresh();
        }
        if self.separate {
            return;
        }
        let one_at_a_time = Arc::clone(&self.vigil.speaking);
        self.background("vigil speech", move |app| {
            let _turn = lock(&one_at_a_time);
            if let Some(home) = app.vigil_home() {
                prepare_speech(home, &home.load());
            }
        });
    }

    /// The keys that lock do nothing while others are being chosen.
    pub fn rest_vigil_keys(&self, rest: bool) {
        if let Some(background) = &*lock(&self.vigil.background) {
            background.rest_keys(rest);
        }
    }

    /// Can it be locked from here?
    pub fn can_lock(&self) -> bool {
        !self.separate && self.vigil_home().is_some_and(|home| home.load().has_pin())
    }

    pub fn lock_pc(&self) {
        let Some(home) = self.vigil_home().filter(|_| !self.separate) else { return };
        if let Err(problem) = start_lock(home) {
            self.tell_problem(AREA, &problem);
        }
    }

    #[cfg(not(test))]
    pub fn vigil_facts(&self) -> Facts {
        let screens = soltex_vigil::monitors();
        Facts {
            screens: screens.into_iter().map(|m| Screen { id: m.id, name: m.name, area: m.area, main: m.main }).collect(),
            battery: soltex_vigil::has_battery(),
            no_password: soltex_vigil::no_windows_password(),
            at_sign_in: soltex_vigil::locks_at_sign_in(),
            shortcut: soltex_vigil::has_desktop_shortcut(),
            signs_in: soltex_vigil::signin::is_installed(),
        }
    }
    #[cfg(test)]
    pub fn vigil_facts(&self) -> Facts {
        lock(&self.made_up).vigil.facts.clone()
    }
}

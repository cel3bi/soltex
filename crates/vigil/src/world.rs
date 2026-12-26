//! Everything the lock can do outside its own windows, in one place, so that trying it out and testing it can swap in things that
//! do nothing.

use std::io;
use std::process::Child;
use std::sync::Arc;

use crate::alerts::{Alerts, Web};
use crate::camera::Webcams;
use crate::config::VigilConfig;
use crate::cover;
use crate::displays::Monitors;
use crate::home::Home;
use crate::panels::Ddc;
use crate::power::Power;
use crate::sound;
use crate::volume::{self, Speakers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The lock.
    Real,
    /// The owner has a look at it: real windows, and nothing else.
    Try,
    /// The same, starting with the alarm, and its sound.
    TryAlarm,
    /// A test, on a desktop nobody sees.
    Test,
}

impl Mode {
    /// In seconds. `None`: until someone unlocks it.
    pub(crate) fn lasts(self) -> Option<u64> {
        match self {
            Self::Real => None,
            Self::Try => Some(20),
            Self::TryAlarm => Some(12),
            Self::Test => Some(45),
        }
    }
}

/// Starts the guard, given what it shares with the lock.
pub(crate) type SpawnGuard = Arc<dyn Fn(&str) -> io::Result<Child> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct World {
    pub(crate) home: Home,
    pub(crate) mode: Mode,
    pub(crate) power: Arc<dyn Power>,
    pub(crate) ddc: Arc<dyn Ddc>,
    pub(crate) monitors: Arc<dyn Monitors>,
    pub(crate) speakers: Arc<dyn Speakers>,
    pub(crate) output: sound::Open,
    /// `None`: nothing is filmed.
    pub(crate) webcams: Option<Arc<dyn Webcams>>,
    /// `None`: nothing is sent.
    pub(crate) web: Option<Web>,
    pub(crate) guard: Option<SpawnGuard>,
    pub(crate) cover: Option<cover::Launch>,
    /// It ends by itself after this long.
    pub(crate) max_seconds: Option<u64>,
    /// Instead of what the settings say.
    pub(crate) countdown_seconds: Option<i32>,
    /// Told what to do by a test.
    #[cfg(test)]
    pub(crate) script: Option<crate::testing::Script>,
}

impl World {
    /// Nothing really gets locked.
    pub(crate) fn pretend(&self) -> bool {
        self.mode != Mode::Real
    }

    /// The owner is only having a look.
    pub(crate) fn trying(&self) -> bool {
        matches!(self.mode, Mode::Try | Mode::TryAlarm)
    }

    pub(crate) fn alerts(&self, config: &VigilConfig) -> Alerts {
        if self.trying() { Alerts::none(&self.home) } else { Alerts::new(&self.home, config, self.web.clone()) }
    }

    /// Puts the speakers back after a lock that died with them turned up.
    pub(crate) fn recover_volume(&self) {
        let _com = crate::mf::Com::start();
        volume::recover(&self.home, &*self.speakers);
    }
}

#[cfg(test)]
pub(crate) mod pretend {
    use super::*;
    use crate::displays;
    use crate::panels::NoSwitches;
    use crate::power::Harmless;
    use crate::sound::Silent;
    use crate::volume::NoSpeakers;

    /// Where nothing really happens.
    pub(crate) fn in_folder(home: Home) -> World {
        World {
            mode: Mode::Test,
            power: Arc::new(Harmless { home: home.clone(), hidden: true }),
            ddc: Arc::new(NoSwitches),
            monitors: Arc::new(displays::pretend::Pretend::new("MAIN 0 0 1600 900")),
            speakers: Arc::new(NoSpeakers),
            output: Arc::new(|| Box::new(Silent::new())),
            webcams: None,
            web: None,
            guard: None,
            cover: None,
            max_seconds: Mode::Test.lasts(),
            countdown_seconds: Some(4),
            script: None,
            home,
        }
    }

    pub(crate) fn world() -> World {
        in_folder(Home::at(std::env::temp_dir().join(format!("vigil-unit-{}-world", std::process::id()))))
    }
}

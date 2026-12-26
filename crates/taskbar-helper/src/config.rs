//! What the app passes when it loads the helper: `key=...|event=...|log=...` and a few options for tests.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    /// The settings key under HKCU.
    pub key: String,
    /// The base of the event's name.
    pub event: String,
    /// Empty for no log.
    pub log: PathBuf,
    /// More window classes that count as taskbars (a test host's).
    pub taskbar_classes: Vec<String>,
    /// `match=size`: taskbars are matched by size alone, as if their islands did not know their windows.
    pub match_by_size: bool,
    pub verbose: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            key: r"Software\Soltex\Taskbar".into(),
            event: r"Local\SoltexTaskbar2".into(),
            log: PathBuf::new(),
            taskbar_classes: Vec::new(),
            match_by_size: false,
            verbose: false,
        }
    }
}

impl Config {
    /// Unknown options are ignored.
    pub fn parse(text: &str) -> Self {
        let mut config = Self::default();
        for (name, value) in text.split('|').filter_map(|option| option.split_once('=')).filter(|(_, value)| !value.is_empty()) {
            match name {
                "key" => config.key = value.into(),
                "event" => config.event = value.into(),
                "log" => config.log = value.into(),
                "taskbarClasses" => config.taskbar_classes = value.split(',').filter(|class| !class.is_empty()).map(Into::into).collect(),
                "match" => config.match_by_size = value == "size",
                "verbose" => config.verbose = value == "1",
                _ => {}
            }
        }
        config
    }
}

static CURRENT: LazyLock<RwLock<Arc<Config>>> = LazyLock::new(RwLock::default);

pub fn current() -> Arc<Config> {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn set(config: Config) {
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(config);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_read() {
        let config =
            Config::parse(r"key=Software\X|event=Local\Y|log=C:\a b\helper.log|taskbarClasses=A,,B|match=size|verbose=1|later=2|odd");
        assert_eq!(config.key, r"Software\X");
        assert_eq!(config.event, r"Local\Y");
        assert_eq!(config.log, PathBuf::from(r"C:\a b\helper.log"));
        assert_eq!(config.taskbar_classes, ["A", "B"]);
        assert!(config.match_by_size && config.verbose);
        assert_eq!(Config::parse("key=|event=|match=other"), Config::default());
    }
}

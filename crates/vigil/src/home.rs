//! Where Vigil keeps its things, and its log.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::clock::Stamp;
use crate::crypto;

/// Vigil's data folder. Cheap to clone. Everything that reads settings, writes a log line or names something there can be only
/// one of is given one of these, so a test with a folder of its own can't touch the owner's.
#[derive(Clone, Debug)]
pub struct Home(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    folder: PathBuf,
    suffix: String,
    log: Mutex<()>,
}

const LOG_LIMIT: u64 = 512 * 1024;

impl Home {
    /// `%LOCALAPPDATA%\Vigil`. `None` if Windows won't say where that is.
    pub fn real() -> Option<Self> {
        let folder = soltex_win::paths::local_app_data()?.join("Vigil");
        let _ = fs::create_dir_all(&folder);
        Some(Self::new(folder, String::new()))
    }

    /// Another folder, for tests. Its lock, tray and settings are separate from everyone else's.
    pub fn at(folder: impl Into<PathBuf>) -> Self {
        let folder = folder.into();
        let _ = fs::create_dir_all(&folder);
        let hash = crypto::hex(&crypto::sha256(folder.to_string_lossy().as_bytes()));
        Self::new(folder, format!("-test-{}", &hash[..12]))
    }

    fn new(folder: PathBuf, suffix: String) -> Self {
        Self(Arc::new(Inner { folder, suffix, log: Mutex::new(()) }))
    }

    pub fn folder(&self) -> &Path {
        &self.0.folder
    }

    pub fn config_file(&self) -> PathBuf {
        self.0.folder.join("vigil.json")
    }

    /// The owner's sounds, copied here when they were picked.
    pub fn sounds(&self) -> PathBuf {
        self.0.folder.join("sounds")
    }

    /// The owner's pictures and videos.
    pub fn pictures(&self) -> PathBuf {
        self.0.folder.join("pictures")
    }

    /// Not the real one: a test's, which must not share names with the owner's lock.
    pub fn is_test(&self) -> bool {
        !self.0.suffix.is_empty()
    }

    /// Locking, and what's set up in Windows for it, always go by the real folder. With another one there's nothing to start or change.
    pub(crate) fn must_be_real(&self) -> Result<(), String> {
        if self.is_test() { Err("Not available while running with a separate profile folder.".into()) } else { Ok(()) }
    }

    /// The name of something there can be only one of in this Windows session.
    pub(crate) fn name(&self, base: &str) -> String {
        format!("Local\\{base}{}", self.0.suffix)
    }

    /// One line in `vigil.log`. Never a PIN, a password, a hash, an alert link or a token. Never fails.
    pub fn log(&self, message: impl AsRef<str>) {
        let _writing = self.0.log.lock().unwrap_or_else(PoisonError::into_inner);
        let file = self.0.folder.join("vigil.log");
        if fs::metadata(&file).is_ok_and(|info| info.len() > LOG_LIMIT) {
            let _ = fs::rename(&file, self.0.folder.join("vigil.log.old"));
        }
        let line = format!("{} [{}] {}\r\n", Stamp::now().log(), std::process::id(), message.as_ref());
        // One write, so lines from the lock and its guard don't mix.
        if let Ok(mut log) = OpenOptions::new().append(true).create(true).open(&file) {
            let _ = log.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
pub(crate) mod scratch {
    use super::Home;
    use std::ops::Deref;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A data folder that goes away with the test.
    pub(crate) struct Scratch(Home);

    impl Scratch {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!("vigil-unit-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            Self(Home::at(std::env::temp_dir().join(name)))
        }

        /// One that passes for the owner's, to see where that would put things. Nothing may be started or written with it.
        pub(crate) fn like_the_real_one() -> Self {
            Self(Home::new(Self::new().folder().to_owned(), String::new()))
        }

        pub(crate) fn log_text(&self) -> String {
            std::fs::read_to_string(self.0.folder().join("vigil.log")).unwrap_or_default()
        }
    }

    impl Deref for Scratch {
        type Target = Home;
        fn deref(&self) -> &Home {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.folder());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scratch::Scratch;
    use super::*;

    #[test]
    fn logs_lines_and_starts_over_when_it_is_long() {
        let home = Scratch::new();
        home.log("Locked: test.");
        let text = home.log_text();
        assert!(text.ends_with(&format!("[{}] Locked: test.\r\n", std::process::id())), "{text}");
        fs::write(home.folder().join("vigil.log"), vec![b'x'; LOG_LIMIT as usize + 1]).unwrap();
        home.log("Again.");
        assert!(home.log_text().len() < 100);
        assert!(home.folder().join("vigil.log.old").exists());
    }

    #[test]
    fn two_folders_never_share_a_name() {
        let (one, two) = (Scratch::new(), Scratch::new());
        assert!(one.name("Vigil-lock").starts_with("Local\\Vigil-lock-test-"));
        assert_ne!(one.name("Vigil-lock"), two.name("Vigil-lock"));
        assert_eq!(one.name("x"), Home::at(one.folder()).name("x"));
    }
}

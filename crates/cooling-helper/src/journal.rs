//! How the driven headers were set before, kept on disk. If the helper is killed, the next one can still give them back.

use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use soltex_win::files;
use soltex_win::registry::{self, Hive};

use crate::chip::Setting;
use crate::files::existing_folder;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Entry {
    pub chip: String,
    /// Counts chips of the same kind.
    pub index: usize,
    pub header: usize,
    pub before: Setting,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Contents {
    boot: u32,
    headers: Vec<Entry>,
}

pub struct Journal {
    path: PathBuf,
    /// Counts starts of Windows. A start sets the chip up afresh, so an older journal means nothing.
    boot: Option<u32>,
}

impl Journal {
    pub fn new(path: PathBuf) -> Self {
        let key = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters";
        Self { path, boot: registry::read_u32(Hive::LocalMachine, key, "BootId") }
    }

    /// The headers a helper that was cut off left driven since Windows started.
    pub fn left_over(&self) -> Vec<Entry> {
        let read = files::read_limited(&self.path, 64 * 1024).ok();
        let contents = read.and_then(|bytes| serde_json::from_slice::<Contents>(&bytes).ok());
        contents.filter(|contents| Some(contents.boot) == self.boot).map(|contents| contents.headers).unwrap_or_default()
    }

    pub fn save(&self, headers: Vec<Entry>) -> io::Result<()> {
        if headers.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        let boot = self.boot.ok_or_else(|| io::Error::other("Windows doesn't say when it was started."))?;
        files::write_atomic(existing_folder(&self.path)?, &serde_json::to_vec(&Contents { boot, headers })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_journal_since_windows_started_counts() {
        let folder = std::env::temp_dir().join(format!("soltex-journal-{}", std::process::id()));
        let path = folder.join("headers.json");
        let journal = |boot| Journal { path: path.clone(), boot };
        let before = Setting { mode: 0x40, duty: 90, regulated: true };
        let entry = Entry { chip: "nct6798d".into(), index: 0, header: 2, before };
        assert!(journal(Some(7)).left_over().is_empty());
        assert!(journal(Some(7)).save(vec![entry.clone()]).is_err() && !folder.exists(), "it made a folder anyone can change");
        std::fs::create_dir_all(&folder).unwrap();
        journal(Some(7)).save(vec![entry.clone()]).unwrap();
        assert_eq!(journal(Some(7)).left_over(), std::slice::from_ref(&entry));
        assert!(journal(Some(8)).left_over().is_empty() && journal(None).left_over().is_empty());
        assert!(journal(None).save(vec![entry]).is_err());
        std::fs::write(&path, "{").unwrap();
        assert!(journal(Some(7)).left_over().is_empty());
        journal(Some(7)).save(Vec::new()).unwrap();
        journal(Some(7)).save(Vec::new()).unwrap();
        assert!(!path.exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

//! Files taken out of harm's way, and the signed list of where they came from.

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf, absolute};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::audit::new_id;
use crate::crypto::{hex, sha256_of};
use crate::outcome::{Cancel, invalid};
use crate::paths::{is_inside, move_new, plain_file};
use crate::stamp;
use crate::store::{Key, Store};

const MOST: usize = 2_000;

/// Names one file in quarantine.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ItemId(String);

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A file in quarantine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuarantineEntry {
    pub id: ItemId,
    /// Where it was.
    pub original_path: PathBuf,
    stored_file_name: String,
    sha256: String,
    #[serde(rename = "originalLength")]
    pub size: u64,
    /// Why it is here.
    pub detection: String,
    #[serde(rename = "quarantinedAtUtc", with = "stamp")]
    pub at: SystemTime,
}

impl QuarantineEntry {
    pub fn name(&self) -> String {
        crate::paths::file_name(&self.original_path)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    entries: Vec<QuarantineEntry>,
}

pub(crate) struct Quarantine {
    root: PathBuf,
    files: PathBuf,
    index: Store<Index>,
    /// One move at a time; the list and the files must agree.
    turn: Mutex<()>,
}

impl Quarantine {
    pub(crate) fn new(root: &Path, state: &Path, key: Arc<Key>) -> Self {
        Self { root: root.to_owned(), files: root.join("files"), index: Store::new(state, "quarantine-index", key), turn: Mutex::default() }
    }

    /// The newest first.
    pub(crate) fn list(&self) -> io::Result<Vec<QuarantineEntry>> {
        let mut entries = self.index.load()?.entries;
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.at));
        Ok(entries)
    }

    pub(crate) fn add(&self, path: &Path, detection: &str, cancel: &Cancel) -> io::Result<QuarantineEntry> {
        let source = plain_file(path)?;
        if is_inside(&self.root, &source) {
            return Err(invalid("The file is already in quarantine."));
        }
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        fs::create_dir_all(&self.files)?;
        let sha256 = hash(&source, cancel)?;
        let id = new_id()?;
        let entry = QuarantineEntry {
            stored_file_name: format!("{}.blocked", id.replace('-', "")),
            id: ItemId(id),
            sha256,
            size: fs::metadata(&source)?.len(),
            detection: detection.chars().take(500).collect(),
            original_path: source.clone(),
            at: SystemTime::now(),
        };
        // Listed before it is moved: if the PC stops in between, the file is still where it was, not lost in here.
        self.index.update(|index| {
            if index.entries.len() >= MOST {
                return Err(invalid("Quarantine is full. Delete something from it first."));
            }
            index.entries.push(entry.clone());
            Ok(())
        })?;
        let stored = self.files.join(&entry.stored_file_name);
        let moved = move_new(&source, &stored).and_then(|()| check(&stored, &entry.sha256));
        if let Err(error) = moved {
            if stored.exists() {
                move_new(&stored, &source)?;
            }
            self.forget(&entry.id)?;
            return Err(error);
        }
        Ok(entry)
    }

    /// Puts the file back and says where it is now: under another name if the old one is taken.
    pub(crate) fn restore(&self, id: &ItemId) -> io::Result<(QuarantineEntry, PathBuf)> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let (entry, stored) = self.find(id)?;
        if !stored.exists() {
            return Err(invalid("The file is no longer in quarantine. Microsoft Defender may have removed it."));
        }
        check(&stored, &entry.sha256)?;
        let target = self.restored_path(&entry.original_path)?;
        fs::create_dir_all(target.parent().ok_or_else(|| invalid("The file has no folder to go back to."))?)?;
        move_new(&stored, &target)?;
        if let Err(error) = self.forget(id) {
            move_new(&target, &stored)?;
            return Err(error);
        }
        Ok((entry, target))
    }

    /// For good.
    pub(crate) fn delete(&self, id: &ItemId) -> io::Result<QuarantineEntry> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let (entry, stored) = self.find(id)?;
        match fs::remove_file(stored) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => self.forget(id)?,
        }
        Ok(entry)
    }

    fn find(&self, id: &ItemId) -> io::Result<(QuarantineEntry, PathBuf)> {
        let entry = self.index.load()?.entries.into_iter().find(|entry| entry.id == *id);
        let entry = entry.ok_or_else(|| invalid("That file is no longer on the list."))?;
        // Only ever a name, never a way out of the folder.
        let name = Path::new(&entry.stored_file_name);
        if name.file_name() != Some(name.as_os_str()) || entry.stored_file_name.contains(':') {
            return Err(invalid("The quarantine list is damaged."));
        }
        let stored = self.files.join(name);
        Ok((entry, stored))
    }

    fn forget(&self, id: &ItemId) -> io::Result<()> {
        self.index.update(|index| {
            index.entries.retain(|entry| entry.id != *id);
            Ok(())
        })
    }

    fn restored_path(&self, original: &Path) -> io::Result<PathBuf> {
        let original = absolute(original)?;
        if is_inside(&self.root, &original) {
            return Err(invalid("The quarantine list is damaged."));
        }
        if fs::symlink_metadata(&original).is_err() {
            return Ok(original);
        }
        let mut name = original.file_stem().unwrap_or_default().to_os_string();
        name.push(format!(".restored-{}", stamp::for_file_name(SystemTime::now())));
        if let Some(extension) = original.extension() {
            name.push(".");
            name.push(extension);
        }
        Ok(original.with_file_name(name))
    }
}

fn hash(path: &Path, cancel: &Cancel) -> io::Result<String> {
    Ok(hex(&sha256_of(File::open(path)?, cancel)?))
}

fn check(path: &Path, sha256: &str) -> io::Result<()> {
    if hash(path, &Cancel::new())? == sha256 { Ok(()) } else { Err(invalid("The file changed while it was being moved.")) }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::store::tests::fixed_key;
    use crate::testing::Folder;

    fn quarantine(folder: &Folder) -> Quarantine {
        Quarantine::new(&folder.0.join("quarantine"), &folder.0.join("state"), fixed_key(&folder.0))
    }

    fn add(quarantine: &Quarantine, path: &Path) -> QuarantineEntry {
        quarantine.add(path, "test", &Cancel::new()).unwrap()
    }

    fn stored(folder: &Folder) -> usize {
        fs::read_dir(folder.0.join("quarantine").join("files")).map_or(0, Iterator::count)
    }

    #[test]
    fn a_file_goes_in_and_comes_back() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let file = folder.write("in/a.exe", b"content");
        let entry = add(&quarantine, &file);
        assert!(!file.exists() && stored(&folder) == 1);
        assert_eq!((entry.name(), entry.size, entry.detection.as_str()), ("a.exe".into(), 7, "test"));
        // Times are saved in steps of 100 ns, which is all Windows' clock gives.
        assert_eq!(quarantine.list().unwrap(), std::slice::from_ref(&entry));

        // Its folder may be gone by then.
        fs::remove_dir(file.parent().unwrap()).unwrap();
        let (restored, path) = quarantine.restore(&entry.id).unwrap();
        assert_eq!((restored, &path), (entry, &file));
        assert_eq!(fs::read(&file).unwrap(), b"content");
        assert!(quarantine.list().unwrap().is_empty() && stored(&folder) == 0);
    }

    #[test]
    fn restoring_never_replaces_a_file() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let file = folder.write("a.tar.gz", b"old");
        let entry = add(&quarantine, &file);
        fs::write(&file, b"new").unwrap();
        let (_, path) = quarantine.restore(&entry.id).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("a.tar.restored-20") && name.ends_with(".gz") && name.len() == "a.tar.restored-20261113-120000.gz".len());
        assert_eq!((fs::read(&file).unwrap(), fs::read(&path).unwrap()), (b"new".to_vec(), b"old".to_vec()));
    }

    #[test]
    fn deleting_is_for_good_and_works_without_the_file() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let (one, two) = (add(&quarantine, &folder.write("1", b"1")), add(&quarantine, &folder.write("2", b"2")));
        assert_eq!(quarantine.delete(&one.id).unwrap(), one);
        assert!(quarantine.delete(&one.id).is_err() && quarantine.restore(&one.id).is_err());
        fs::remove_dir_all(folder.0.join("quarantine").join("files")).unwrap();
        assert!(quarantine.restore(&two.id).unwrap_err().to_string().contains("no longer in quarantine"));
        assert_eq!(quarantine.list().unwrap().len(), 1);
        quarantine.delete(&two.id).unwrap();
        assert!(quarantine.list().unwrap().is_empty());
    }

    #[test]
    fn a_changed_file_is_not_restored() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let file = folder.write("a", b"content");
        let entry = add(&quarantine, &file);
        fs::write(folder.0.join("quarantine").join("files").join(&entry.stored_file_name), b"other").unwrap();
        assert!(quarantine.restore(&entry.id).is_err());
        assert!(!file.exists() && quarantine.list().unwrap().len() == 1);
    }

    #[test]
    fn a_file_that_cannot_be_moved_stays_and_is_not_listed() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let file = folder.write("a", b"content");
        // Others may read it, but not take it away.
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
        let error = quarantine.add(&file, "test", &Cancel::new()).unwrap_err();
        assert!(crate::outcome::is_in_use(&error), "{error}");
        drop(held);
        assert!(file.exists() && quarantine.list().unwrap().is_empty());
        assert!(quarantine.add(&folder.0, "test", &Cancel::new()).is_err());
        assert!(quarantine.add(&folder.0.join("none"), "test", &Cancel::new()).is_err());
    }

    #[test]
    fn a_damaged_list_moves_nothing() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let entry = add(&quarantine, &folder.write("a", b"a"));
        let other = folder.write("b", b"b");
        folder.write("state/quarantine-index.json", b"{}");
        assert!(quarantine.add(&other, "test", &Cancel::new()).is_err() && other.exists());
        assert!(quarantine.restore(&entry.id).is_err() && quarantine.delete(&entry.id).is_err());
        assert_eq!(stored(&folder), 1);
    }

    #[test]
    fn a_name_on_the_list_cannot_lead_out_of_the_folder() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let outside = folder.write("outside.txt", b"mine");
        for name in [r"..\..\outside.txt", "../../outside.txt", outside.to_str().unwrap(), "a:b", "..", ""] {
            let mut entry = add(&quarantine, &folder.write("a", b"a"));
            entry.stored_file_name = name.into();
            quarantine
                .index
                .update(|index| {
                    index.entries = vec![entry.clone()];
                    Ok(())
                })
                .unwrap();
            assert!(quarantine.delete(&entry.id).is_err() && quarantine.restore(&entry.id).is_err(), "{name}");
        }
        assert_eq!(fs::read(outside).unwrap(), b"mine");
    }

    #[test]
    fn the_quarantine_itself_stays_out_and_has_a_limit() {
        let folder = Folder::new();
        let quarantine = quarantine(&folder);
        let entry = add(&quarantine, &folder.write("a", b"a"));
        let inside = folder.0.join("quarantine").join("files").join(&entry.stored_file_name);
        assert!(quarantine.add(&inside, "test", &Cancel::new()).is_err() && inside.exists());
        quarantine
            .index
            .update(|index| {
                index.entries = vec![entry.clone(); MOST];
                Ok(())
            })
            .unwrap();
        let file = folder.write("b", b"b");
        assert!(quarantine.add(&file, "test", &Cancel::new()).unwrap_err().to_string().contains("full"));
        assert!(file.exists());
    }

    #[test]
    fn the_list_is_written_the_way_it_always_was() {
        let entry = QuarantineEntry {
            id: ItemId("3f2504e0-4f89-41d3-9a0c-0305e82c3301".into()),
            original_path: r"C:\Files\a.exe".into(),
            stored_file_name: "3f2504e04f8941d39a0c0305e82c3301.blocked".into(),
            sha256: "AB".into(),
            size: 7,
            detection: "x".into(),
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_794_571_200),
        };
        let json = r#"{"entries":[{"id":"3f2504e0-4f89-41d3-9a0c-0305e82c3301","originalPath":"C:\\Files\\a.exe","storedFileName":"3f2504e04f8941d39a0c0305e82c3301.blocked","sha256":"AB","originalLength":7,"detection":"x","quarantinedAtUtc":"2026-11-13T12:00:00.0000000+00:00"}]}"#;
        assert_eq!(serde_json::to_string(&Index { entries: vec![entry.clone()] }).unwrap(), json);
        // Times without the zeros at the end load as well.
        let index: Index = serde_json::from_str(&json.replace(".0000000", "")).unwrap();
        assert_eq!(index.entries, [entry]);
    }
}

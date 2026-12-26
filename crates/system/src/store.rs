//! Lists that notice when somebody else changed them.
//!
//! Each list is JSON in an envelope signed with a key only this Windows account can read. The generation before the last
//! change stays next to it as `.bak`, and takes over when the newer file is damaged.

use std::fs;
use std::io;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use soltex_win::{dpapi, files};

use crate::crypto::{hmac, random, same};
use crate::outcome::invalid;
use crate::paths;

const MAGIC: &[u8; 8] = b"SLTXST01";
const VERSION: i32 = 1;
const HEADER: usize = 24;
const MAC: usize = 32;
const LARGEST: usize = 4 * 1024 * 1024;

/// The key every signed file here is signed with, made the first time it is needed.
pub(crate) struct Key {
    path: PathBuf,
    known: Mutex<Option<[u8; 32]>>,
}

impl Key {
    /// `folder` is where the lists are.
    pub(crate) fn new(folder: &Path) -> Arc<Self> {
        Arc::new(Self { path: folder.join("state.key"), known: Mutex::default() })
    }

    pub(crate) fn get(&self) -> io::Result<[u8; 32]> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.is_none() {
            *known = Some(self.read_or_make()?);
        }
        known.ok_or_else(|| invalid("The security key is missing."))
    }

    fn read_or_make(&self) -> io::Result<[u8; 32]> {
        match self.read() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            read => return read,
        }
        let sealed = dpapi::protect(&random::<32>()?, b"").map_err(|_| io::Error::other("Windows could not protect the security key."))?;
        let fresh = self.path.with_extension(format!("key.{}.tmp", std::process::id()));
        files::write_atomic(&fresh, &sealed)?;
        let moved = paths::move_new(&fresh, &self.path);
        if moved.is_err() {
            let _ = fs::remove_file(&fresh);
        }
        match self.read() {
            // Another Soltex was faster; its key is the one that counts.
            Ok(key) => Ok(key),
            Err(error) => Err(moved.err().unwrap_or(error)),
        }
    }

    fn read(&self) -> io::Result<[u8; 32]> {
        let sealed = files::read_limited(&self.path, 16 * 1024)?;
        let key = dpapi::unprotect(&sealed, b"").ok().and_then(|key| key.try_into().ok());
        key.ok_or_else(|| invalid("The security key belongs to another Windows account or is damaged."))
    }
}

pub(crate) struct Store<T> {
    current: PathBuf,
    backup: PathBuf,
    /// The signature of a list from before it had an envelope.
    old_mac: PathBuf,
    domain: Vec<u8>,
    key: Arc<Key>,
    /// Held during every load and save.
    turn: Mutex<()>,
    _content: PhantomData<fn() -> T>,
}

struct Generation<T> {
    number: u64,
    raw: Vec<u8>,
    value: T,
}

enum Found<T> {
    Missing,
    /// Something else, such as a list from before there were envelopes.
    Plain,
    Damaged,
    Valid(Generation<T>),
}

fn damaged() -> io::Error {
    invalid("The list was changed by something other than Soltex, or is damaged.")
}

impl<T: DeserializeOwned + Default> Store<T> {
    pub(crate) fn new(folder: &Path, name: &str, key: Arc<Key>) -> Self {
        Self {
            current: folder.join(format!("{name}.json")),
            backup: folder.join(format!("{name}.json.bak")),
            old_mac: folder.join(format!("{name}.mac")),
            domain: format!("Soltex.AuthenticatedJsonStore/{name}/v1").into_bytes(),
            key,
            turn: Mutex::default(),
            _content: PhantomData,
        }
    }

    /// The default when nothing was saved yet.
    pub(crate) fn load(&self) -> io::Result<T> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(self.newest()?.map(|generation| generation.value).unwrap_or_default())
    }

    /// Changes the list and saves it. Nothing is saved when `change` fails.
    pub(crate) fn update<R>(&self, change: impl FnOnce(&mut T) -> io::Result<R>) -> io::Result<R>
    where
        T: Serialize,
    {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut value, number, raw) = match self.newest()? {
            Some(last) => (last.value, last.number, Some(last.raw)),
            None => (T::default(), 0, None),
        };
        let result = change(&mut value)?;
        let envelope = self.seal(number + 1, &serde_json::to_vec(&value)?)?;
        if let Some(raw) = raw {
            files::write_atomic(&self.backup, &raw)?;
        }
        files::write_atomic(&self.current, &envelope)?;
        Ok(result)
    }

    fn newest(&self) -> io::Result<Option<Generation<T>>> {
        let old = self.old_mac.exists();
        let found = match (self.read(&self.current)?, self.read(&self.backup)?) {
            (Found::Missing, Found::Missing) if !old => return Ok(None),
            (Found::Valid(current), Found::Valid(backup)) if current.number == backup.number && current.raw != backup.raw => {
                return Err(invalid("Two different versions of the list claim to be the newest."));
            }
            (Found::Valid(current), Found::Valid(backup)) if current.number < backup.number => self.restore(backup)?,
            (Found::Valid(current), Found::Missing | Found::Plain | Found::Damaged) if old => {
                // It was being moved into its envelope when something stopped it.
                files::write_atomic(&self.backup, &current.raw)?;
                current
            }
            (Found::Valid(current), _) => current,
            (_, Found::Valid(backup)) => self.restore(backup)?,
            (Found::Plain, _) if old => self.move_in()?,
            _ => return Err(damaged()),
        };
        if old {
            let _ = fs::remove_file(&self.old_mac);
        }
        Ok(Some(found))
    }

    fn restore(&self, backup: Generation<T>) -> io::Result<Generation<T>> {
        files::write_atomic(&self.current, &backup.raw)?;
        Ok(backup)
    }

    fn move_in(&self) -> io::Result<Generation<T>> {
        let payload = files::read_limited(&self.current, LARGEST as u64)?;
        let expected = files::read_limited(&self.old_mac, MAC as u64)?;
        if !same(&expected, &hmac(&self.key.get()?, &[&payload])?) {
            return Err(damaged());
        }
        let value = serde_json::from_slice(&payload).map_err(|_| damaged())?;
        let raw = self.seal(1, &payload)?;
        files::write_atomic(&self.current, &raw)?;
        files::write_atomic(&self.backup, &raw)?;
        Ok(Generation { number: 1, raw, value })
    }

    fn read(&self, path: &Path) -> io::Result<Found<T>> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Found::Missing),
            Ok(file) if !file.is_file() => return Ok(Found::Damaged),
            _ => {}
        }
        // A file that can't be read for the moment must not make an older one count as the newest.
        let raw = match files::read_limited(path, (HEADER + LARGEST + MAC) as u64) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(Found::Damaged),
            Err(error) => return Err(error),
        };
        if !raw.starts_with(MAGIC) {
            return Ok(Found::Plain);
        }
        let opened = self.open(&raw)?;
        Ok(opened.map_or(Found::Damaged, |(number, value)| Found::Valid(Generation { number, raw, value })))
    }

    /// `None` unless every byte is as it was signed.
    fn open(&self, raw: &[u8]) -> io::Result<Option<(u64, T)>> {
        let Some((signed, mac)) = raw.split_last_chunk::<MAC>() else { return Ok(None) };
        if signed.len() <= HEADER || !same(mac, &hmac(&self.key.get()?, &[&self.domain, signed])?) {
            return Ok(None);
        }
        let (header, payload) = signed.split_at(HEADER);
        let (version, length) = (&header[8..12], &header[20..24]);
        let number = header[12..20].try_into().map_or(0, u64::from_le_bytes);
        if version != VERSION.to_le_bytes() || length != (payload.len() as i32).to_le_bytes() || number == 0 {
            return Ok(None);
        }
        Ok(serde_json::from_slice(payload).ok().map(|value| (number, value)))
    }

    fn seal(&self, number: u64, payload: &[u8]) -> io::Result<Vec<u8>> {
        if payload.is_empty() || payload.len() > LARGEST {
            return Err(invalid("The list is too long to save."));
        }
        let mut raw = Vec::with_capacity(HEADER + payload.len() + MAC);
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&VERSION.to_le_bytes());
        raw.extend_from_slice(&number.to_le_bytes());
        raw.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        raw.extend_from_slice(payload);
        let mac = hmac(&self.key.get()?, &[&self.domain, &raw])?;
        raw.extend_from_slice(&mac);
        Ok(raw)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::testing::Folder;

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    struct List {
        items: Vec<String>,
    }

    /// A key that needs no DPAPI, so the signed bytes in these tests are always the same.
    pub(crate) fn fixed_key(folder: &Path) -> Arc<Key> {
        Arc::new(Key { path: folder.join("state.key"), known: Mutex::new(Some([7; 32])) })
    }

    /// What a list looks like on disk.
    pub(crate) fn sealed(folder: &Path, name: &str, payload: &[u8]) -> Vec<u8> {
        Store::<List>::new(folder, name, fixed_key(folder)).seal(1, payload).unwrap()
    }

    fn store(folder: &Folder) -> Store<List> {
        Store::new(&folder.0, "list", fixed_key(&folder.0))
    }

    fn add(store: &Store<List>, item: &str) {
        store
            .update(|list| {
                list.items.push(item.into());
                Ok(())
            })
            .unwrap();
    }

    fn items(store: &Store<List>) -> Vec<String> {
        store.load().unwrap().items
    }

    fn flip(path: &Path) {
        let mut raw = fs::read(path).unwrap();
        raw[30] ^= 1;
        fs::write(path, raw).unwrap();
    }

    #[test]
    fn the_envelope_has_not_changed() {
        let folder = Folder::new();
        let store = store(&folder);
        add(&store, "a");
        let raw = fs::read(folder.0.join("list.json")).unwrap();
        let payload = br#"{"items":["a"]}"#;
        let mut expected = b"SLTXST01\x01\0\0\0\x01\0\0\0\0\0\0\0\x0f\0\0\0".to_vec();
        expected.extend_from_slice(payload);
        let mac = hmac(&[7; 32], &[b"Soltex.AuthenticatedJsonStore/list/v1", &expected]).unwrap();
        expected.extend_from_slice(&mac);
        assert_eq!(raw, expected);
        assert!(!folder.0.join("list.json.bak").exists());
    }

    #[test]
    fn keeps_the_generation_before() {
        let folder = Folder::new();
        let store = store(&folder);
        assert_eq!(store.load().unwrap(), List::default());
        assert!(!folder.0.join("list.json").exists());
        for item in ["a", "b", "c"] {
            add(&store, item);
        }
        assert_eq!(items(&store), ["a", "b", "c"]);
        // Damage falls back to the generation before, and the file is whole again.
        flip(&folder.0.join("list.json"));
        assert_eq!(items(&store), ["a", "b"]);
        fs::remove_file(folder.0.join("list.json.bak")).unwrap();
        assert_eq!(items(&store), ["a", "b"]);
        add(&store, "d");
        fs::remove_file(folder.0.join("list.json")).unwrap();
        assert_eq!(items(&store), ["a", "b"]);
    }

    #[test]
    fn a_list_changed_by_hand_is_refused_and_kept() {
        let folder = Folder::new();
        let store = store(&folder);
        add(&store, "a");
        flip(&folder.0.join("list.json"));
        let damaged = fs::read(folder.0.join("list.json")).unwrap();
        assert!(store.load().is_err());
        assert!(store.update(|_| Ok(())).is_err());
        assert_eq!(fs::read(folder.0.join("list.json")).unwrap(), damaged);
        // Plain JSON without its signature is no better.
        fs::write(folder.0.join("list.json"), br#"{"items":["evil"]}"#).unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn another_lists_envelope_is_refused() {
        let folder = Folder::new();
        let other: Store<List> = Store::new(&folder.0, "other", fixed_key(&folder.0));
        add(&other, "a");
        fs::copy(folder.0.join("other.json"), folder.0.join("list.json")).unwrap();
        assert!(store(&folder).load().is_err());
    }

    #[test]
    fn two_newest_lists_are_refused() {
        let folder = Folder::new();
        let store = store(&folder);
        let (one, two) = (store.seal(3, br#"{"items":["a"]}"#).unwrap(), store.seal(3, br#"{"items":["b"]}"#).unwrap());
        folder.write("list.json", &one);
        folder.write("list.json.bak", &two);
        assert!(store.load().is_err());
        folder.write("list.json.bak", &store.seal(4, br#"{"items":["c"]}"#).unwrap());
        assert_eq!(items(&store), ["c"]);
    }

    #[test]
    fn a_failed_change_saves_nothing() {
        let folder = Folder::new();
        let store = store(&folder);
        add(&store, "a");
        let before = fs::read(folder.0.join("list.json")).unwrap();
        let failed: io::Result<()> = store.update(|list| {
            list.items.clear();
            Err(invalid("No."))
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(folder.0.join("list.json")).unwrap(), before);
    }

    #[test]
    fn lists_from_before_envelopes_move_in() {
        let folder = Folder::new();
        let store = store(&folder);
        let payload = br#"{"items":["old"]}"#;
        folder.write("list.json", payload);
        assert!(store.load().is_err());
        folder.write("list.mac", &hmac(&[7; 32], &[payload]).unwrap());
        assert_eq!(items(&store), ["old"]);
        assert!(!folder.0.join("list.mac").exists());
        for name in ["list.json", "list.json.bak"] {
            assert!(fs::read(folder.0.join(name)).unwrap().starts_with(MAGIC));
        }

        // Stopped after the first of the two files.
        folder.write("list.json.bak", payload);
        folder.write("list.mac", &[1; 32]);
        assert_eq!(items(&store), ["old"]);
        assert!(fs::read(folder.0.join("list.json.bak")).unwrap().starts_with(MAGIC));

        let folder = Folder::new();
        folder.write("list.json", payload);
        folder.write("list.mac", &[1; 32]);
        assert!(self::store(&folder).load().is_err());
    }

    #[test]
    fn unknown_fields_are_skipped() {
        let folder = Folder::new();
        let store = store(&folder);
        folder.write("list.json", &store.seal(1, br#"{"later":1,"items":["a"]}"#).unwrap());
        assert_eq!(items(&store), ["a"]);
    }

    #[test]
    fn the_key_is_made_once_and_sealed() {
        let folder = Folder::new();
        let key = Key::new(&folder.0).get().unwrap();
        assert_eq!(Key::new(&folder.0).get().unwrap(), key);
        let sealed = fs::read(folder.0.join("state.key")).unwrap();
        assert!(!sealed.windows(32).any(|part| part == key));
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);

        fs::write(folder.0.join("state.key"), b"junk").unwrap();
        assert!(Key::new(&folder.0).get().is_err());
        assert_eq!(fs::read(folder.0.join("state.key")).unwrap(), b"junk");
    }
}

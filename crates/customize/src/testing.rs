//! Fakes the tests share: no test changes a Windows setting.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use soltex_win::registry::{Hive, delete_tree};

use crate::catalog::{Setting, Target, setting};
use crate::guard;
use crate::registry::RegistryStore;
use crate::value::RegistryValue;

fn unique() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A folder of its own, removed afterwards.
pub struct TempFolder(PathBuf);

impl TempFolder {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("soltex-customize-{}", unique()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A key of its own under `HKCU\Software\SoltexTests`, removed afterwards.
pub struct RegistrySandbox {
    pub path: String,
}

impl RegistrySandbox {
    pub fn new(name: &str) -> Self {
        Self { path: format!(r"Software\SoltexTests\{}-{name}", unique()) }
    }
}

impl Drop for RegistrySandbox {
    fn drop(&mut self) {
        let _ = delete_tree(Hive::CurrentUser, &self.path);
    }
}

pub fn find(id: &str) -> &'static Setting {
    setting(id).unwrap_or_else(|| panic!("no setting {id}"))
}

type Place = (Hive, String, String);

fn place(hive: Hive, path: &str, name: &str) -> Place {
    (hive, path.to_ascii_lowercase(), name.to_ascii_lowercase())
}

#[derive(Default)]
pub struct Faults {
    /// Names whose writes are dropped without an error, as a protection driver does.
    pub ignored: HashSet<String>,
    /// Names whose writes are refused.
    pub denied: HashSet<String>,
    /// Names that can't be read.
    pub unreadable: HashSet<String>,
}

/// A registry in memory.
#[derive(Default)]
pub struct MemoryRegistry {
    values: Mutex<HashMap<Place, RegistryValue>>,
    faults: Mutex<Faults>,
    pub writes: AtomicU32,
}

impl MemoryRegistry {
    pub fn faults(&self) -> MutexGuard<'_, Faults> {
        self.faults.lock().unwrap()
    }

    pub fn set(&self, target: &Target, value: RegistryValue) {
        self.set_at(Hive::CurrentUser, target.path, target.name, value);
    }

    pub fn set_at(&self, hive: Hive, path: &str, name: &str, value: RegistryValue) {
        let mut values = self.values.lock().unwrap();
        match value {
            RegistryValue::Absent => values.remove(&place(hive, path, name)),
            value => values.insert(place(hive, path, name), value),
        };
    }

    pub fn get(&self, target: &Target) -> RegistryValue {
        self.get_at(Hive::CurrentUser, target.path, target.name)
    }

    pub fn get_at(&self, hive: Hive, path: &str, name: &str) -> RegistryValue {
        self.values.lock().unwrap().get(&place(hive, path, name)).cloned().unwrap_or_default()
    }
}

impl RegistryStore for MemoryRegistry {
    fn read(&self, hive: Hive, path: &str, name: &str) -> io::Result<RegistryValue> {
        if self.faults().unreadable.contains(name) {
            return Err(io::Error::from_raw_os_error(1450));
        }
        Ok(self.get_at(hive, path, name))
    }

    fn write(&self, path: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
        assert!(!guard::is_denied(path, name), r"a protected value was written: {path}\{name}");
        let faults = self.faults();
        if faults.denied.contains(name) {
            return Err(io::Error::from_raw_os_error(5));
        }
        if !faults.ignored.contains(name) {
            self.writes.fetch_add(1, Ordering::Relaxed);
            self.set_at(Hive::CurrentUser, path, name, value.clone());
        }
        Ok(())
    }
}

/// A clock that moves a second each time it is read.
pub fn ticking_clock() -> Arc<dyn Fn() -> SystemTime + Send + Sync> {
    let seconds = AtomicU32::new(0);
    Arc::new(move || UNIX_EPOCH + Duration::from_secs(1_800_000_000 + u64::from(seconds.fetch_add(1, Ordering::Relaxed))))
}

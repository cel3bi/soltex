//! The registry behind a trait, so tests never touch the real one.

use std::io;

use soltex_win::registry::{self, Hive, Value};
use soltex_win::wide;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_VALUE_TYPE, RegCloseKey, RegDeleteKeyExW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::core::PCWSTR;

use crate::guard;
use crate::value::RegistryValue;

/// Reads the current user's and the PC's values; writes only the current user's.
pub trait RegistryStore: Send + Sync {
    fn read(&self, hive: Hive, path: &str, name: &str) -> io::Result<RegistryValue>;
    /// Writes a value of `HKEY_CURRENT_USER`, or removes it when `value` is absent.
    fn write(&self, path: &str, name: &str, value: &RegistryValue) -> io::Result<()>;
}

/// The real registry. It can't write outside `HKEY_CURRENT_USER`, so nothing here needs administrator rights or
/// reaches other people's accounts.
pub struct WindowsRegistry;

impl RegistryStore for WindowsRegistry {
    fn read(&self, hive: Hive, path: &str, name: &str) -> io::Result<RegistryValue> {
        read(hive, path, name)
    }

    fn write(&self, path: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
        if guard::is_denied(path, name) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, guard::REFUSED));
        }
        write(Hive::CurrentUser, path, name, value)?;
        if !value.exists() {
            remove_empty_keys(CLASS_IDS, path);
        }
        Ok(())
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn root(hive: Hive) -> io::Result<HKEY> {
    match hive {
        Hive::CurrentUser => Ok(HKEY_CURRENT_USER),
        Hive::LocalMachine => Ok(HKEY_LOCAL_MACHINE),
        Hive::ClassesRoot | Hive::Users => Err(io::Error::new(io::ErrorKind::InvalidInput, "Only this account and this PC are read.")),
    }
}

/// Reads the bytes as they are stored, so undo can put back exactly what was there (empty strings in a list included).
pub(crate) fn read(hive: Hive, path: &str, name: &str) -> io::Result<RegistryValue> {
    let (path, name) = (wide(path), wide(name));
    let mut key = HKEY::default();
    let code = unsafe { RegOpenKeyExW(root(hive)?, PCWSTR(path.as_ptr()), None, KEY_READ | KEY_WOW64_64KEY, &mut key) };
    if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
        return Ok(RegistryValue::Absent);
    }
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code.0 as i32));
    }
    let key = Key(key);
    let mut bytes = vec![0_u8; 256];
    loop {
        let (mut kind, mut size) = (REG_VALUE_TYPE::default(), bytes.len() as u32);
        let code =
            unsafe { RegQueryValueExW(key.0, PCWSTR(name.as_ptr()), None, Some(&mut kind), Some(bytes.as_mut_ptr()), Some(&mut size)) };
        match code {
            ERROR_SUCCESS => return Ok(RegistryValue::from_raw(kind.0, &bytes[..size as usize])),
            ERROR_FILE_NOT_FOUND => return Ok(RegistryValue::Absent),
            ERROR_MORE_DATA => bytes.resize((size as usize).max(bytes.len() * 2), 0),
            other => return Err(io::Error::from_raw_os_error(other.0 as i32)),
        }
    }
}

/// Writes or removes a value without any check of its own: callers decide what may be written.
pub(crate) fn write(hive: Hive, path: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
    if !value.exists() {
        return registry::delete(hive, path, name);
    }
    let Some((kind, bytes)) = value.to_raw() else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "This value has a registry type this app does not change."));
    };
    registry::write(hive, path, name, &Value::Other(kind, bytes))
}

const CLASS_IDS: &str = r"Software\Classes\CLSID\";

/// A per-user COM override counts while its key exists, even empty, so removing the value isn't enough: empty keys go
/// too, up to the class id itself. Failing to tidy up doesn't undo the change, so it isn't reported.
fn remove_empty_keys(root: &str, path: &str) {
    if !guard::starts_with(path, root) {
        return;
    }
    let mut current = path.trim_end_matches('\\');
    while current.len() > root.len() {
        if registry::key_exists(Hive::CurrentUser, current) {
            let empty = |names: io::Result<Vec<String>>| names.is_ok_and(|names| names.is_empty());
            if !empty(registry::value_names(Hive::CurrentUser, current)) || !empty(registry::subkeys(Hive::CurrentUser, current)) {
                return;
            }
            let code = unsafe { RegDeleteKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(current).as_ptr()), KEY_WOW64_64KEY.0, None) };
            if code != ERROR_SUCCESS {
                return;
            }
        }
        let Some((parent, _)) = current.rsplit_once('\\') else { return };
        current = parent;
    }
}

/// True when Windows (or a driver guarding the value) refused access.
pub(crate) fn denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

/// The error as a sentence, without the number Rust adds.
pub(crate) fn plain(error: &io::Error) -> String {
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(end) if error.raw_os_error().is_some() => text[..end].to_owned(),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::RegistrySandbox;

    #[test]
    fn real_values_keep_their_type() {
        let sandbox = RegistrySandbox::new("types");
        let values = [
            RegistryValue::Dword(-1),
            RegistryValue::Qword(5),
            RegistryValue::text(""),
            RegistryValue::Expand(r"%SystemRoot%\x".into()),
            RegistryValue::Multi(vec!["a".into(), String::new(), "b".into()]),
            RegistryValue::Multi(vec![]),
            RegistryValue::Binary((0..=255).cycle().take(1000).collect()),
            RegistryValue::Untyped(vec![9]),
        ];
        for value in values {
            WindowsRegistry.write(&sandbox.path, "v", &value).unwrap();
            assert_eq!(WindowsRegistry.read(Hive::CurrentUser, &sandbox.path, "v").unwrap(), value);
        }
        WindowsRegistry.write(&sandbox.path, "v", &RegistryValue::Absent).unwrap();
        assert_eq!(WindowsRegistry.read(Hive::CurrentUser, &sandbox.path, "v").unwrap(), RegistryValue::Absent);
    }

    #[test]
    fn refused_writes_leave_no_key_behind() {
        let sandbox = RegistrySandbox::new("refused");
        let path = format!(r"{}\Windows Defender", sandbox.path);
        let error = WindowsRegistry.write(&path, "DisableAntiSpyware", &RegistryValue::Dword(1)).unwrap_err();
        assert!(!denied(&error) && plain(&error) == guard::REFUSED);
        assert!(WindowsRegistry.write(&path, "x", &RegistryValue::Unsupported("AA==".into())).is_err());
        assert!(!registry::key_exists(Hive::CurrentUser, &path));
    }

    #[test]
    fn removing_a_class_override_removes_its_empty_keys() {
        let sandbox = RegistrySandbox::new("classes");
        let root = format!(r"{}\CLSID\", sandbox.path);
        let (class, server) = (format!("{root}{{id}}"), format!(r"{root}{{id}}\InprocServer32"));
        write(Hive::CurrentUser, &server, "", &RegistryValue::text("")).unwrap();
        write(Hive::CurrentUser, &class, "kept", &RegistryValue::Dword(1)).unwrap();
        write(Hive::CurrentUser, &server, "", &RegistryValue::Absent).unwrap();
        remove_empty_keys(&root, &server);
        assert!(!registry::key_exists(Hive::CurrentUser, &server) && registry::key_exists(Hive::CurrentUser, &class));
        write(Hive::CurrentUser, &class, "kept", &RegistryValue::Absent).unwrap();
        remove_empty_keys(&root, &class);
        assert!(!registry::key_exists(Hive::CurrentUser, &class));
        assert!(registry::key_exists(Hive::CurrentUser, root.trim_end_matches('\\')), "the CLSID key itself stays");
        remove_empty_keys(&root, &sandbox.path);
        assert!(registry::key_exists(Hive::CurrentUser, &sandbox.path), "keys outside the class ids are never removed");
    }

    #[test]
    fn errors_read_as_sentences() {
        let error = io::Error::from_raw_os_error(5);
        assert!(denied(&error) && !plain(&error).contains("os error"), "{}", plain(&error));
        assert_eq!(plain(&io::Error::other("As it is.")), "As it is.");
    }
}

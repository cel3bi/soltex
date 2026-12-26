//! Registry values with their exact types, so a change can be undone to what was there before.

use std::io;

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_BINARY,
    REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::wide;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
    ClassesRoot,
    Users,
}

impl Hive {
    fn handle(self) -> HKEY {
        match self {
            Self::CurrentUser => HKEY_CURRENT_USER,
            Self::LocalMachine => HKEY_LOCAL_MACHINE,
            Self::ClassesRoot => HKEY_CLASSES_ROOT,
            Self::Users => HKEY_USERS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Dword(u32),
    Qword(u64),
    Text(String),
    /// `REG_EXPAND_SZ`, with its variables not expanded.
    Expand(String),
    Multi(Vec<String>),
    Binary(Vec<u8>),
    /// Any other type, kept byte for byte.
    Other(u32, Vec<u8>),
}

impl Value {
    pub fn as_u32(&self) -> Option<u32> {
        if let Self::Dword(value) = self { Some(*value) } else { None }
    }
    pub fn as_text(&self) -> Option<&str> {
        if let Self::Text(value) | Self::Expand(value) = self { Some(value) } else { None }
    }

    fn decode(kind: REG_VALUE_TYPE, bytes: Vec<u8>) -> Self {
        let units = || -> Vec<u16> { bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect() };
        match kind {
            REG_DWORD if bytes.len() == 4 => Self::Dword(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
            REG_QWORD if bytes.len() == 8 => Self::Qword(u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default())),
            REG_SZ => Self::Text(crate::from_wide(&units())),
            REG_EXPAND_SZ => Self::Expand(crate::from_wide(&units())),
            REG_MULTI_SZ => Self::Multi(units().split(|u| *u == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()),
            REG_BINARY => Self::Binary(bytes),
            other => Self::Other(other.0, bytes),
        }
    }

    fn encode(&self) -> (REG_VALUE_TYPE, Vec<u8>) {
        let bytes = |units: Vec<u16>| units.into_iter().flat_map(u16::to_le_bytes).collect();
        match self {
            Self::Dword(value) => (REG_DWORD, value.to_le_bytes().to_vec()),
            Self::Qword(value) => (REG_QWORD, value.to_le_bytes().to_vec()),
            Self::Text(value) => (REG_SZ, bytes(wide(value))),
            Self::Expand(value) => (REG_EXPAND_SZ, bytes(wide(value))),
            Self::Multi(values) => (REG_MULTI_SZ, bytes(values.iter().flat_map(wide).chain(Some(0)).collect())),
            Self::Binary(value) => (REG_BINARY, value.clone()),
            Self::Other(kind, value) => (REG_VALUE_TYPE(*kind), value.clone()),
        }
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

fn check(code: WIN32_ERROR) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code.0 as i32)) }
}

fn missing(code: WIN32_ERROR) -> bool {
    code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND
}

fn open(hive: Hive, path: &str) -> io::Result<Option<Key>> {
    let mut key = HKEY::default();
    let code = unsafe { RegOpenKeyExW(hive.handle(), PCWSTR(wide(path).as_ptr()), None, KEY_READ | KEY_WOW64_64KEY, &mut key) };
    if missing(code) {
        return Ok(None);
    }
    check(code).map(|()| Some(Key(key)))
}

/// The value, or `None` when the key or the value isn't there. An empty `name` is the key's default value.
pub fn read(hive: Hive, path: &str, name: &str) -> io::Result<Option<Value>> {
    let Some(key) = open(hive, path)? else { return Ok(None) };
    let name = wide(name);
    let mut size = 0_u32;
    let mut kind = REG_VALUE_TYPE::default();
    loop {
        let mut bytes = vec![0_u8; size as usize];
        let data = (size > 0).then_some(bytes.as_mut_ptr());
        let code = unsafe { RegQueryValueExW(key.0, PCWSTR(name.as_ptr()), None, Some(&mut kind), data, Some(&mut size)) };
        if missing(code) {
            return Ok(None);
        }
        // Asked for the size only, or the value grew in between: go round with a buffer that fits.
        if code == ERROR_MORE_DATA || (code == ERROR_SUCCESS && data.is_none() && size > 0) {
            continue;
        }
        check(code)?;
        bytes.truncate(size as usize);
        return Ok(Some(Value::decode(kind, bytes)));
    }
}

pub fn read_u32(hive: Hive, path: &str, name: &str) -> Option<u32> {
    read(hive, path, name).ok().flatten().and_then(|value| value.as_u32())
}

pub fn read_text(hive: Hive, path: &str, name: &str) -> Option<String> {
    read(hive, path, name).ok().flatten().and_then(|value| value.as_text().map(str::to_owned))
}

/// Writes the value, creating the key when needed.
pub fn write(hive: Hive, path: &str, name: &str, value: &Value) -> io::Result<()> {
    let mut key = HKEY::default();
    check(unsafe {
        RegCreateKeyExW(
            hive.handle(),
            PCWSTR(wide(path).as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            None,
            &mut key,
            None,
        )
    })?;
    let key = Key(key);
    let (kind, bytes) = value.encode();
    check(unsafe { RegSetValueExW(key.0, PCWSTR(wide(name).as_ptr()), None, kind, Some(&bytes)) })
}

/// Removes the value. Fine when it isn't there.
pub fn delete(hive: Hive, path: &str, name: &str) -> io::Result<()> {
    let mut key = HKEY::default();
    let code = unsafe { RegOpenKeyExW(hive.handle(), PCWSTR(wide(path).as_ptr()), None, KEY_SET_VALUE | KEY_WOW64_64KEY, &mut key) };
    if missing(code) {
        return Ok(());
    }
    check(code)?;
    let key = Key(key);
    let code = unsafe { RegDeleteValueW(key.0, PCWSTR(wide(name).as_ptr())) };
    if missing(code) { Ok(()) } else { check(code) }
}

/// Removes a key and everything under it. Fine when it isn't there.
pub fn delete_tree(hive: Hive, path: &str) -> io::Result<()> {
    if path.trim_matches('\\').is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Refusing to remove a whole hive."));
    }
    let code = unsafe { RegDeleteTreeW(hive.handle(), PCWSTR(wide(path).as_ptr())) };
    if missing(code) { Ok(()) } else { check(code) }
}

pub fn key_exists(hive: Hive, path: &str) -> bool {
    matches!(open(hive, path), Ok(Some(_)))
}

/// Names of the keys directly under `path`; empty when it isn't there.
pub fn subkeys(hive: Hive, path: &str) -> io::Result<Vec<String>> {
    names(hive, path, 256, |key, index, buffer, length| unsafe { RegEnumKeyExW(key, index, Some(buffer), length, None, None, None, None) })
}

/// Names of the values in `path`; empty when it isn't there.
pub fn value_names(hive: Hive, path: &str) -> io::Result<Vec<String>> {
    names(hive, path, 16_384, |key, index, buffer, length| unsafe {
        RegEnumValueW(key, index, Some(buffer), length, None, None, None, None)
    })
}

fn names(hive: Hive, path: &str, capacity: usize, next: impl Fn(HKEY, u32, PWSTR, *mut u32) -> WIN32_ERROR) -> io::Result<Vec<String>> {
    let Some(key) = open(hive, path)? else { return Ok(Vec::new()) };
    let mut buffer = vec![0_u16; capacity];
    let mut found = Vec::new();
    for index in 0.. {
        let mut length = capacity as u32;
        let code = next(key.0, index, PWSTR(buffer.as_mut_ptr()), &mut length);
        if code == ERROR_NO_MORE_ITEMS {
            break;
        }
        check(code)?;
        found.push(String::from_utf16_lossy(&buffer[..length as usize]));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_round_trips_and_deletes() {
        let path = format!(r"Software\SoltexTests\{}", std::process::id());
        let values = [
            Value::Dword(7),
            Value::Qword(u64::MAX),
            Value::Text("Grüße".into()),
            Value::Text(String::new()),
            Value::Expand(r"%TEMP%\x".into()),
            Value::Multi(vec!["a".into(), "b c".into()]),
            Value::Binary(vec![0, 1, 255]),
            Value::Binary(Vec::new()),
        ];
        for (index, value) in values.iter().enumerate() {
            let name = format!("v{index}");
            write(Hive::CurrentUser, &path, &name, value).unwrap();
            assert_eq!(read(Hive::CurrentUser, &path, &name).unwrap().as_ref(), Some(value));
        }
        assert_eq!(value_names(Hive::CurrentUser, &path).unwrap().len(), values.len());
        delete(Hive::CurrentUser, &path, "v0").unwrap();
        delete(Hive::CurrentUser, &path, "v0").unwrap();
        assert_eq!(read(Hive::CurrentUser, &path, "v0").unwrap(), None);
        delete_tree(Hive::CurrentUser, &path).unwrap();
        assert!(!key_exists(Hive::CurrentUser, &path));
        assert!(subkeys(Hive::CurrentUser, &path).unwrap().is_empty());
        assert!(delete_tree(Hive::CurrentUser, "\\").is_err());
    }
}

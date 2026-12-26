//! A registry value, or its absence, with its exact type.

use std::fmt;

use serde::{Deserialize, Serialize};

const REG_NONE: u32 = 0;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_BINARY: u32 = 3;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;
const REG_QWORD: u32 = 11;

/// What a registry value holds. Not being there is a real state: Windows then uses its own default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "Stored", into = "Stored")]
pub enum RegistryValue {
    #[default]
    Absent,
    Dword(i32),
    Qword(i64),
    Text(String),
    /// Text with variables such as `%SystemRoot%`, not expanded.
    Expand(String),
    Multi(Vec<String>),
    Binary(Vec<u8>),
    /// Data without a type (`REG_NONE`).
    Untyped(Vec<u8>),
    /// Any other type, or data that can't be put back exactly. Never written, so such a value is never changed.
    Unsupported(String),
}

impl RegistryValue {
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    pub fn exists(&self) -> bool {
        *self != Self::Absent
    }

    /// A DWORD, QWORD or decimal text value as a number.
    pub(crate) fn number(&self) -> Option<i64> {
        match self {
            Self::Dword(value) => Some(i64::from(*value)),
            Self::Qword(value) => Some(*value),
            Self::Text(value) => value.trim().parse().ok(),
            _ => None,
        }
    }

    pub(crate) fn from_raw(kind: u32, bytes: &[u8]) -> Self {
        let decoded = match (kind, bytes.len()) {
            (REG_DWORD, 4) => bytes.try_into().ok().map(|b| Self::Dword(i32::from_le_bytes(b))),
            (REG_QWORD, 8) => bytes.try_into().ok().map(|b| Self::Qword(i64::from_le_bytes(b))),
            (REG_SZ, _) => string(bytes).map(Self::Text),
            (REG_EXPAND_SZ, _) => string(bytes).map(Self::Expand),
            (REG_MULTI_SZ, _) => strings(bytes).map(Self::Multi),
            (REG_BINARY, _) => Some(Self::Binary(bytes.to_vec())),
            (REG_NONE, _) => Some(Self::Untyped(bytes.to_vec())),
            _ => None,
        };
        decoded.unwrap_or_else(|| Self::Unsupported(to_base64(bytes)))
    }

    /// The registry type and data to write; `None` for a value that is never written.
    pub(crate) fn to_raw(&self) -> Option<(u32, Vec<u8>)> {
        let wide = |text: &str| -> Vec<u8> { text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect() };
        Some(match self {
            Self::Absent | Self::Unsupported(_) => return None,
            Self::Dword(value) => (REG_DWORD, value.to_le_bytes().to_vec()),
            Self::Qword(value) => (REG_QWORD, value.to_le_bytes().to_vec()),
            Self::Text(value) => (REG_SZ, wide(value)),
            Self::Expand(value) => (REG_EXPAND_SZ, wide(value)),
            Self::Multi(values) => (REG_MULTI_SZ, values.iter().flat_map(|v| wide(v)).chain([0, 0]).collect()),
            Self::Binary(value) => (REG_BINARY, value.clone()),
            Self::Untyped(value) => (REG_NONE, value.clone()),
        })
    }
}

/// How people see a value, for example in "it read back as 1".
impl fmt::Display for RegistryValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("(not set)"),
            Self::Dword(value) => write!(f, "{value}"),
            Self::Qword(value) => write!(f, "{value}"),
            Self::Text(value) | Self::Expand(value) => f.write_str(value),
            Self::Multi(values) => f.write_str(&values.join("; ")),
            Self::Binary(_) | Self::Untyped(_) | Self::Unsupported(_) => f.write_str("binary data"),
        }
    }
}

/// `None` when the data isn't valid text, which could not be put back exactly.
fn string(bytes: &[u8]) -> Option<String> {
    let mut units = units(bytes)?;
    if units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16(&units).ok()
}

fn strings(bytes: &[u8]) -> Option<Vec<String>> {
    let units = units(bytes)?;
    let mut found = units.split(|unit| *unit == 0).map(String::from_utf16).collect::<Result<Vec<_>, _>>().ok()?;
    // What follows the last terminator, and the empty string that ends the list, are not entries.
    if found.last().is_some_and(String::is_empty) {
        found.pop();
        if found.last().is_some_and(String::is_empty) {
            found.pop();
        }
    }
    Some(found)
}

fn units(bytes: &[u8]) -> Option<Vec<u16>> {
    bytes.len().is_multiple_of(2).then(|| bytes.as_chunks().0.iter().map(|&unit| u16::from_le_bytes(unit)).collect())
}

/// The journal's form: numbers as decimal text, every string of a list followed by a zero, bytes as base64.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Stored {
    #[serde(default)]
    exists: bool,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    text: Option<String>,
}

impl From<Stored> for RegistryValue {
    fn from(stored: Stored) -> Self {
        if !stored.exists {
            return Self::Absent;
        }
        let text = stored.text.unwrap_or_default();
        let decoded = match stored.kind.as_str() {
            "DWord" => text.parse().ok().map(Self::Dword),
            "QWord" => text.parse().ok().map(Self::Qword),
            "Text" => Some(Self::Text(text.clone())),
            "ExpandText" => Some(Self::Expand(text.clone())),
            "MultiText" if text.is_empty() => Some(Self::Multi(Vec::new())),
            "MultiText" => text.strip_suffix('\0').map(|list| Self::Multi(list.split('\0').map(str::to_owned).collect())),
            "Binary" => from_base64(&text).map(Self::Binary),
            "Untyped" => from_base64(&text).map(Self::Untyped),
            _ => None,
        };
        decoded.unwrap_or(Self::Unsupported(text))
    }
}

impl From<RegistryValue> for Stored {
    fn from(value: RegistryValue) -> Self {
        let (kind, text) = match value {
            RegistryValue::Absent => return Self { exists: false, kind: "DWord".into(), text: None },
            RegistryValue::Dword(value) => ("DWord", value.to_string()),
            RegistryValue::Qword(value) => ("QWord", value.to_string()),
            RegistryValue::Text(value) => ("Text", value),
            RegistryValue::Expand(value) => ("ExpandText", value),
            RegistryValue::Multi(values) => ("MultiText", values.iter().flat_map(|v| [v.as_str(), "\0"]).collect()),
            RegistryValue::Binary(value) => ("Binary", to_base64(&value)),
            RegistryValue::Untyped(value) => ("Untyped", to_base64(&value)),
            RegistryValue::Unsupported(value) => ("Unsupported", value),
        };
        Self { exists: true, kind: kind.into(), text: Some(text) }
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn to_base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().chain([&0, &0]).take(3).fold(0_u32, |all, b| all << 8 | u32::from(*b));
        for index in 0..4 {
            let digit = ALPHABET[(group >> (18 - 6 * index) & 63) as usize];
            text.push(if index <= chunk.len() { digit.into() } else { '=' });
        }
    }
    text
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || text.len() - digits.len() > 2 || digits.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    for chunk in digits.as_bytes().chunks(4) {
        let mut group = 0_u32;
        for index in 0..4 {
            let value = chunk.get(index).map_or(Some(0), |digit| ALPHABET.iter().position(|a| a == digit))?;
            group = group << 6 | value as u32;
        }
        bytes.extend_from_slice(&group.to_be_bytes()[1..chunk.len()]);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(value: &RegistryValue) -> String {
        serde_json::to_string(value).unwrap()
    }

    #[test]
    fn journal_form_is_the_one_already_on_disk() {
        for (value, json) in [
            (RegistryValue::Absent, r#"{"Exists":false,"Kind":"DWord","Text":null}"#),
            (RegistryValue::Dword(-1), r#"{"Exists":true,"Kind":"DWord","Text":"-1"}"#),
            (RegistryValue::Qword(i64::MAX), r#"{"Exists":true,"Kind":"QWord","Text":"9223372036854775807"}"#),
            (RegistryValue::text(""), r#"{"Exists":true,"Kind":"Text","Text":""}"#),
            (RegistryValue::Expand(r"%A%\x".into()), r#"{"Exists":true,"Kind":"ExpandText","Text":"%A%\\x"}"#),
            (RegistryValue::Multi(vec!["a".into(), String::new()]), r#"{"Exists":true,"Kind":"MultiText","Text":"a\u0000\u0000"}"#),
            (RegistryValue::Multi(vec![]), r#"{"Exists":true,"Kind":"MultiText","Text":""}"#),
            (RegistryValue::Binary(vec![1, 0, 0, 0]), r#"{"Exists":true,"Kind":"Binary","Text":"AQAAAA=="}"#),
            (RegistryValue::Untyped(vec![9]), r#"{"Exists":true,"Kind":"Untyped","Text":"CQ=="}"#),
            (RegistryValue::Unsupported("AAAA".into()), r#"{"Exists":true,"Kind":"Unsupported","Text":"AAAA"}"#),
        ] {
            assert_eq!(stored(&value), json);
            assert_eq!(serde_json::from_str::<RegistryValue>(json).unwrap(), value);
        }
    }

    #[test]
    fn malformed_or_unknown_data_is_kept_but_never_written() {
        for json in [
            r#"{"Exists":true,"Kind":"DWord","Text":"x"}"#,
            r#"{"Exists":true,"Kind":"Binary","Text":"%%"}"#,
            r#"{"Exists":true,"Kind":"MultiText","Text":"no end"}"#,
            r#"{"Exists":true,"Kind":"Later","Text":"1","More":2}"#,
        ] {
            let value: RegistryValue = serde_json::from_str(json).unwrap();
            assert!(matches!(value, RegistryValue::Unsupported(_)) && value.to_raw().is_none(), "{json}");
        }
    }

    #[test]
    fn every_type_survives_the_registry_form() {
        let list = |items: &[&str]| RegistryValue::Multi(items.iter().map(|i| i.to_string()).collect());
        for value in [
            RegistryValue::Dword(i32::MIN),
            RegistryValue::Qword(i64::MAX),
            RegistryValue::text("Größe"),
            RegistryValue::text("a\0b"),
            RegistryValue::Expand(r"%SystemRoot%\x".into()),
            list(&["a", "", "b"]),
            list(&[""]),
            list(&[]),
            RegistryValue::Binary(vec![]),
            RegistryValue::Untyped(vec![9]),
        ] {
            let (kind, bytes) = value.to_raw().unwrap();
            assert_eq!(RegistryValue::from_raw(kind, &bytes), value);
        }
        // Text without its terminator reads the same; what can't be put back exactly is left alone.
        assert_eq!(RegistryValue::from_raw(REG_SZ, &[65, 0]), RegistryValue::text("A"));
        for (kind, bytes) in [(REG_SZ, vec![0, 0xD8, 0, 0]), (REG_SZ, vec![65]), (REG_DWORD, vec![1]), (5, vec![0, 0, 0, 1])] {
            assert!(matches!(RegistryValue::from_raw(kind, &bytes), RegistryValue::Unsupported(_)));
        }
    }

    #[test]
    fn base64_matches_the_standard() {
        for (bytes, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(to_base64(bytes.as_bytes()), text);
            assert_eq!(from_base64(text).unwrap(), bytes.as_bytes());
        }
        for text in ["Zg", "Z===", "Zg==Zg==", "a b="] {
            assert_eq!(from_base64(text), None, "{text}");
        }
    }
}

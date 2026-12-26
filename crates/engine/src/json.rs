//! Reading saved settings so that one unknown or unreadable value costs only itself, not the rest of the file.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// Replaces `target` when `map` holds a readable value under `name` (its first letter may be lower case).
pub(crate) fn read<T: DeserializeOwned>(map: &mut Map<String, Value>, name: &str, target: &mut T) {
    let value = map.remove(name).or_else(|| {
        let mut other = name.to_owned();
        other[..1].make_ascii_lowercase();
        map.remove(&other)
    });
    if let Some(value) = value
        && let Ok(value) = serde_json::from_value(value)
    {
        *target = value;
    }
}

/// A saved record: the struct, its defaults, and JSON under the names the files use.
macro_rules! record {
    ($(#[$meta:meta])* pub struct $name:ident { $($(#[$field_meta:meta])* $json:literal $field:ident: $type:ty = $default:expr,)* }) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Debug, serde::Serialize)]
        pub struct $name {
            $($(#[$field_meta])* #[serde(rename = $json)] pub $field: $type,)*
        }

        impl Default for $name {
            fn default() -> Self {
                Self { $($field: $default,)* }
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let mut map = serde_json::Map::deserialize(deserializer)?;
                let mut value = Self::default();
                $(crate::json::read(&mut map, $json, &mut value.$field);)*
                Ok(value)
            }
        }
    };
}
pub(crate) use record;

/// An enum stored as a number in some files and as its name in others. Both read; `Serialize` writes the number.
macro_rules! numbered {
    ($(#[$meta:meta])* pub enum $name:ident { $($(#[$variant_meta:meta])* $variant:ident = $number:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
        pub enum $name { $($(#[$variant_meta])* $variant = $number,)* }

        impl $name {
            pub const ALL: [Self; [$($number,)*].len()] = [$(Self::$variant,)*];

            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => stringify!($variant),)* }
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_u8(*self as u8)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = serde_json::Value::deserialize(deserializer)?;
                let found = Self::ALL.into_iter().find(|kind| match &value {
                    serde_json::Value::Number(number) => number.as_u64() == Some(*kind as u64),
                    serde_json::Value::String(text) => text.eq_ignore_ascii_case(kind.name()),
                    _ => false,
                });
                found.ok_or_else(|| serde::de::Error::custom(concat!("unknown ", stringify!($name))))
            }
        }
    };
}
pub(crate) use numbered;

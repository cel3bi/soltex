//! Mouse pointer schemes: Windows' own and the ones the person saved in Mouse properties.

use std::io;

use soltex_win::registry::{self, Hive, Value};
use windows::Win32::UI::WindowsAndMessaging::{SPI_SETCURSORS, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW};

/// The name Windows gives its own default scheme.
pub const DEFAULT_POINTERS: &str = "Windows Default";
const CURSORS: &str = r"Control Panel\Cursors";
const AERO: &str = "Windows Aero";
const ROLES: [&str; 17] = [
    "Arrow",
    "Help",
    "AppStarting",
    "Wait",
    "Crosshair",
    "IBeam",
    "NWPen",
    "No",
    "SizeNS",
    "SizeWE",
    "SizeNWSE",
    "SizeNESW",
    "SizeAll",
    "UpArrow",
    "Hand",
    "Pin",
    "Person",
];

/// Where the schemes are.
struct Places<'a> {
    own: (Hive, &'a str),
    shipped: (Hive, &'a str),
    /// The pointers a new account gets.
    new_account: (Hive, &'a str),
}

const WINDOWS: Places<'static> = Places {
    own: (Hive::CurrentUser, r"Control Panel\Cursors\Schemes"),
    shipped: (Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Control Panel\Cursors\Schemes"),
    new_account: (Hive::Users, r".DEFAULT\Control Panel\Cursors"),
};

/// A scheme ready to apply, with one file per role ("" for Windows' built-in pointer).
#[derive(Debug, PartialEq, Eq)]
struct Scheme {
    name: String,
    /// "Scheme Source": 1 the user's own, 2 Windows'.
    source: u32,
    files: Vec<String>,
}

/// Windows' default first, then every other scheme by name.
pub fn pointer_schemes() -> Vec<String> {
    names(&WINDOWS)
}

/// How a scheme is shown.
pub fn pointer_label(name: &str) -> &str {
    if name == DEFAULT_POINTERS { "Windows default" } else { name }
}

/// The scheme in use, as [`pointer_schemes`] names it.
pub fn current_pointers() -> String {
    known_name(registry::read_text(Hive::CurrentUser, CURSORS, ""))
}

/// Switches to a scheme now. Slow: tells every running program, so call it from a worker thread. An error is a sentence for
/// the person.
pub fn apply_pointers(name: &str) -> Result<(), String> {
    const FAILED: &str = "That pointer scheme could not be applied.";
    let scheme = resolve(name, &WINDOWS).ok_or(FAILED)?;
    write(CURSORS, &scheme).map_err(|_| FAILED)?;
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, None, SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) }.map_err(|_| FAILED.into())
}

fn write(key: &str, scheme: &Scheme) -> io::Result<()> {
    let set = |name: &str, value: Value| registry::write(Hive::CurrentUser, key, name, &value);
    for (role, file) in ROLES.iter().zip(&scheme.files) {
        set(role, Value::Expand(file.clone()))?;
    }
    set("Scheme Source", Value::Dword(scheme.source))?;
    set("", Value::Text(scheme.name.clone()))
}

fn names(places: &Places) -> Vec<String> {
    let list = |(hive, path)| registry::value_names(hive, path).unwrap_or_default();
    let mut names: Vec<String> = list(places.shipped).into_iter().chain(list(places.own)).collect();
    names.retain(|name| !name.is_empty() && !name.eq_ignore_ascii_case(DEFAULT_POINTERS));
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by_key(|name| name.to_lowercase());
    names.insert(0, DEFAULT_POINTERS.into());
    names
}

/// Windows writes its default as "Windows Default", as a resource reference ("@main.cpl,-1020") or leaves it empty.
fn known_name(saved: Option<String>) -> String {
    match saved {
        Some(name) if !name.is_empty() && !(name.starts_with('@') && name.to_ascii_lowercase().contains("main.cpl")) => name,
        _ => DEFAULT_POINTERS.into(),
    }
}

/// A scheme the user saved wins over one of Windows' with the same name. `None` when nobody has it.
fn resolve(name: &str, places: &Places) -> Option<Scheme> {
    let read = |(hive, path): (Hive, &str), name: &str| registry::read_text(hive, path, name);
    let scheme = |source, files| Some(Scheme { name: name.into(), source, files });
    if name == DEFAULT_POINTERS {
        if read(places.new_account, ROLES[0]).is_some_and(|arrow| !arrow.is_empty()) {
            return scheme(2, ROLES.iter().map(|role| read(places.new_account, role).unwrap_or_default()).collect());
        }
        return scheme(2, split(&read(places.shipped, AERO).unwrap_or_default()));
    }
    if name.is_empty() {
        return None;
    }
    read(places.own, name)
        .map(|list| (1, list))
        .or_else(|| read(places.shipped, name).map(|list| (2, list)))
        .and_then(|(source, list)| scheme(source, split(&list)))
}

/// A saved scheme is a comma-separated list of files in role order. What follows, such as a display name, doesn't matter.
fn split(list: &str) -> Vec<String> {
    list.split(',').map(|file| file.trim().to_owned()).chain(std::iter::repeat(String::new())).take(ROLES.len()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::RegistrySandbox;

    fn role(name: &str) -> usize {
        ROLES.iter().position(|role| *role == name).unwrap()
    }

    #[test]
    fn schemes_are_found_where_windows_keeps_them() {
        let sandbox = RegistrySandbox::new();
        let (own, shipped, new_account) = (sandbox.key("User"), sandbox.key("System"), sandbox.key("Defaults"));
        let places = Places {
            own: (Hive::CurrentUser, &own),
            shipped: (Hive::CurrentUser, &shipped),
            new_account: (Hive::CurrentUser, &new_account),
        };
        let set = |key: &str, name: &str, text: &str| registry::write(Hive::CurrentUser, key, name, &Value::Expand(text.into())).unwrap();

        assert_eq!(resolve(DEFAULT_POINTERS, &places).unwrap().files, vec![""; 17], "the default always exists");
        let mut aero = vec![""; 17];
        (aero[0], aero[role("Person")]) = (r"%SystemRoot%\cursors\aero_arrow.cur", r"C:\W\aero_person.cur");
        set(&shipped, AERO, &format!(r"{},@C:\W\main.cpl,-1020", aero.join(",")));
        set(&shipped, "Windows Black", r"C:\W\arrow_r.cur, C:\W\help_r.cur");
        set(&own, "Mine", r"C:\Mine\arrow.cur");
        set(&own, "windows black", r"C:\Mine\black.cur");

        let scheme = resolve(DEFAULT_POINTERS, &places).unwrap();
        assert_eq!((scheme.name.as_str(), scheme.source), (DEFAULT_POINTERS, 2));
        assert_eq!(scheme.files, aero, "variables stay as Windows wrote them");
        set(&new_account, "Arrow", r"C:\W\aero_arrow.cur");
        set(&new_account, "Hand", r"C:\W\aero_link.cur");
        let scheme = resolve(DEFAULT_POINTERS, &places).unwrap();
        assert_eq!((scheme.files[role("Hand")].as_str(), scheme.files[role("IBeam")].as_str()), (r"C:\W\aero_link.cur", ""));

        assert_eq!(resolve("Mine", &places).unwrap().source, 1);
        assert_eq!(resolve("Windows Black", &places).unwrap().files[0], r"C:\Mine\black.cur", "the user's own wins");
        assert!(resolve("Nope", &places).is_none() && resolve("", &places).is_none());
        assert_eq!(names(&places).len(), 4);
        assert_eq!(names(&places)[..2], [DEFAULT_POINTERS, "Mine"]);

        let cursors = sandbox.key("Cursors");
        write(&cursors, &resolve("Mine", &places).unwrap()).unwrap();
        assert_eq!(registry::read(Hive::CurrentUser, &cursors, "").unwrap(), Some(Value::Text("Mine".into())));
        assert_eq!(registry::read(Hive::CurrentUser, &cursors, "Arrow").unwrap(), Some(Value::Expand(r"C:\Mine\arrow.cur".into())));
        assert_eq!(registry::read_u32(Hive::CurrentUser, &cursors, "Scheme Source"), Some(1));
        assert_eq!(registry::value_names(Hive::CurrentUser, &cursors).unwrap().len(), 19);
    }

    #[test]
    fn windows_has_several_names_for_its_default() {
        for saved in [None, Some(""), Some("@main.cpl,-1020"), Some(DEFAULT_POINTERS)] {
            assert_eq!(known_name(saved.map(str::to_owned)), DEFAULT_POINTERS);
        }
        assert_eq!(known_name(Some("Windows Black".into())), "Windows Black");
        assert_eq!((pointer_label(DEFAULT_POINTERS), pointer_label("Windows Black")), ("Windows default", "Windows Black"));
    }

    #[test]
    fn this_pc_has_schemes() {
        let names = pointer_schemes();
        assert!(names[0] == DEFAULT_POINTERS && names.len() > 1, "{names:?}");
        assert!(!current_pointers().is_empty());
    }
}

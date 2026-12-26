//! Locking as soon as the owner signs in to Windows.

use std::io;

use soltex_win::registry::{self, Hive, Value};

use crate::start::STARTUP;
use crate::{Home, VIGIL_ARGUMENT};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Task Manager keeps what's been switched off there.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "Vigil";

/// Does Vigil lock when the owner signs in to Windows?
pub fn locks_at_sign_in() -> bool {
    is_on("")
}

/// Has Vigil lock when the owner signs in to Windows, or not.
pub fn set_locks_at_sign_in(home: &Home, on: bool) -> Result<(), String> {
    change(home, "", on)
}

fn change(home: &Home, base: &str, on: bool) -> Result<(), String> {
    home.must_be_real()?;
    let exe = std::env::current_exe().map(|exe| exe.display().to_string());
    let done = exe.and_then(|exe| set(base, &exe, on));
    done.map_err(|error| {
        home.log(format!("Startup entry: {error}"));
        "Windows didn't take that change.".to_owned()
    })
}

fn is_on(base: &str) -> bool {
    let switched_off = registry::read(Hive::CurrentUser, &format!("{base}{APPROVED}"), NAME)
        .is_ok_and(|value| matches!(value, Some(Value::Binary(bytes)) if bytes.first().is_some_and(|first| first & 1 != 0)));
    registry::read_text(Hive::CurrentUser, &format!("{base}{RUN}"), NAME).is_some() && !switched_off
}

fn set(base: &str, exe: &str, on: bool) -> io::Result<()> {
    let (run, approved) = (format!("{base}{RUN}"), format!("{base}{APPROVED}"));
    if on {
        registry::write(Hive::CurrentUser, &run, NAME, &Value::Text(format!("\"{exe}\" {VIGIL_ARGUMENT} {STARTUP}")))?;
    } else {
        registry::delete(Hive::CurrentUser, &run, NAME)?;
    }
    // Without a word there, it's on.
    registry::delete(Hive::CurrentUser, &approved, NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn only_the_real_vigil_changes_it() {
        let key = format!(r"Software\SoltexTests\vigil-startup-home-{}", std::process::id());
        let base = format!(r"{key}\");
        assert!(change(&Scratch::new(), &base, true).is_err());
        assert!(!is_on(&base));
        change(&Scratch::like_the_real_one(), &base, true).unwrap();
        assert!(is_on(&base));
        assert!(change(&Scratch::new(), &base, false).is_err());
        assert!(is_on(&base));
        registry::delete_tree(Hive::CurrentUser, &key).unwrap();
    }

    #[test]
    fn it_follows_what_task_manager_says() {
        let key = format!(r"Software\SoltexTests\vigil-startup-{}", std::process::id());
        let base = format!(r"{key}\");
        assert!(!is_on(&base));
        set(&base, r"C:\Some folder\Soltex.exe", true).unwrap();
        assert!(is_on(&base));
        let line = registry::read_text(Hive::CurrentUser, &format!("{base}{RUN}"), NAME).unwrap();
        assert_eq!(line, r#""C:\Some folder\Soltex.exe" --vigil --startup"#);
        assert!(crate::is_lock_request(&line.split(' ').skip(2).map(str::to_owned).collect::<Vec<_>>()));

        registry::write(Hive::CurrentUser, &format!("{base}{APPROVED}"), NAME, &Value::Binary(vec![3, 0, 0, 0])).unwrap();
        assert!(!is_on(&base));
        set(&base, "Soltex.exe", true).unwrap();
        assert!(is_on(&base), "switched on here, it's on");
        set(&base, "Soltex.exe", false).unwrap();
        assert!(!is_on(&base));
        set(&base, "Soltex.exe", false).unwrap(); // already
        registry::delete_tree(Hive::CurrentUser, &key).unwrap();
    }
}

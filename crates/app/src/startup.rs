//! "Start when I sign in": the app's value in `HKCU\...\Run`, together with the switch Task Manager keeps for it.
//!
//! Task Manager turns an app off without removing its Run value, so both are read, and turning the app on here also turns
//! it back on there.

use std::io;

use soltex_win::registry::{self, Hive, Value};

const NAME: &str = "Soltex";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    On,
    TurnedOffInTaskManager,
}

/// Where the values are. Tests use a key of their own.
pub struct Startup {
    base: String,
    command: String,
}

impl Startup {
    pub fn new() -> Self {
        let path = std::env::current_exe().map(|path| path.display().to_string()).unwrap_or_default();
        Self { base: String::new(), command: format!("\"{path}\" --tray") }
    }

    fn key(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn turned_off(&self) -> bool {
        // The first byte's low bit set (3, 7...) means turned off; no value means on.
        matches!(registry::read(Hive::CurrentUser, &self.key(APPROVED), NAME), Ok(Some(Value::Binary(data))) if data.first().is_some_and(|byte| byte & 1 != 0))
    }

    pub fn state(&self) -> State {
        let ours =
            registry::read_text(Hive::CurrentUser, &self.key(RUN), NAME).is_some_and(|line| line.eq_ignore_ascii_case(&self.command));
        if !ours {
            State::Off
        } else if self.turned_off() {
            State::TurnedOffInTaskManager
        } else {
            State::On
        }
    }

    pub fn set(&self, on: bool) -> io::Result<()> {
        if on {
            registry::write(Hive::CurrentUser, &self.key(RUN), NAME, &Value::Text(self.command.clone()))?;
            if self.turned_off() {
                registry::write(Hive::CurrentUser, &self.key(APPROVED), NAME, &Value::Binary(ON.to_vec()))?;
            }
        } else if self.state() != State::Off {
            registry::delete(Hive::CurrentUser, &self.key(RUN), NAME)?;
            registry::delete(Hive::CurrentUser, &self.key(APPROVED), NAME)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_task_manager_and_leaves_other_copies_alone() {
        let base = format!(r"Software\SoltexTests\startup-{}\", std::process::id());
        let startup = Startup { base: base.clone(), command: "\"C:\\A\\Soltex.exe\" --tray".into() };
        assert_eq!(startup.state(), State::Off);
        startup.set(true).unwrap();
        assert_eq!(startup.state(), State::On);
        registry::write(Hive::CurrentUser, &startup.key(APPROVED), NAME, &Value::Binary(vec![3, 0, 0, 0])).unwrap();
        assert_eq!(startup.state(), State::TurnedOffInTaskManager);
        startup.set(true).unwrap();
        assert_eq!(startup.state(), State::On);

        let other = Startup { base: base.clone(), command: "\"D:\\B\\Soltex.exe\" --tray".into() };
        assert_eq!(other.state(), State::Off);
        other.set(false).unwrap();
        assert_eq!(startup.state(), State::On);
        startup.set(false).unwrap();
        assert_eq!(startup.state(), State::Off);
        registry::delete_tree(Hive::CurrentUser, base.trim_end_matches('\\')).unwrap();
    }
}

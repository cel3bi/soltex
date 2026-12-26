//! A shortcut on the desktop that locks.

use std::path::{Path, PathBuf};
use std::{fs, io};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

use crate::mf::Com;
use crate::start::LOCK;
use crate::{Home, VIGIL_ARGUMENT};

/// Uninstalling removes it by this name too (installer/soltex.iss).
const NAME: &str = "Lock with Vigil.lnk";

fn place() -> Option<PathBuf> {
    soltex_win::paths::desktop().map(|desktop| desktop.join(NAME))
}

/// Is there one on the desktop?
pub fn has_desktop_shortcut() -> bool {
    place().is_some_and(|file| file.is_file())
}

/// Puts one on the desktop, or takes it away.
pub fn set_desktop_shortcut(home: &Home, on: bool) -> Result<(), String> {
    home.must_be_real()?;
    let done = place().ok_or_else(|| io::ErrorKind::NotFound.into()).and_then(|file| change(&file, on));
    done.map_err(|error| {
        home.log(format!("Desktop shortcut: {error}"));
        if on { "The shortcut couldn't be made.".to_owned() } else { "The shortcut couldn't be removed.".to_owned() }
    })
}

fn change(file: &Path, on: bool) -> io::Result<()> {
    if on {
        return Ok(make(file, &std::env::current_exe()?)?);
    }
    match fs::remove_file(file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn make(file: &Path, exe: &Path) -> windows::core::Result<()> {
    let _com = Com::start();
    let exe_text = HSTRING::from(exe);
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&exe_text)?;
        link.SetArguments(&HSTRING::from(format!("{VIGIL_ARGUMENT} {LOCK}")))?;
        link.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(exe)))?;
        link.SetIconLocation(&exe_text, 0)?;
        link.SetDescription(&HSTRING::from("Lock this PC with Vigil"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(file), true)
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Com::STGM_READ;

    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn it_locks_and_can_be_taken_away() {
        let home = Scratch::new();
        let file = home.folder().join(NAME);
        change(&file, true).unwrap();
        let _com = Com::start();
        let (path, arguments) = unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.cast::<IPersistFile>().unwrap().Load(&HSTRING::from(file.as_path()), STGM_READ).unwrap();
            let (mut path, mut arguments) = ([0; 1024], [0; 1024]);
            link.GetPath(&mut path, std::ptr::null_mut(), 0).unwrap();
            link.GetArguments(&mut arguments).unwrap();
            (soltex_win::from_wide(&path), soltex_win::from_wide(&arguments))
        };
        assert!(path.eq_ignore_ascii_case(&std::env::current_exe().unwrap().display().to_string()), "{path}");
        assert_eq!(arguments, "--vigil --lock");
        for _ in 0..2 {
            change(&file, false).unwrap();
            assert!(!file.exists());
        }
    }

    #[test]
    fn only_the_real_vigil_makes_one() {
        assert!(set_desktop_shortcut(&Scratch::new(), true).is_err());
    }
}

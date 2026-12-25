//! Where Soltex keeps its files.

use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_PublicDesktop, FOLDERID_System,
    FOLDERID_Videos, FOLDERID_Windows, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::GUID;

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(text.0.cast()));
        path
    }
}

pub fn local_app_data() -> Option<PathBuf> {
    known(&FOLDERID_LocalAppData)
}
pub fn program_data() -> Option<PathBuf> {
    known(&FOLDERID_ProgramData)
}
pub fn program_files() -> Option<PathBuf> {
    known(&FOLDERID_ProgramFiles)
}
pub fn desktop() -> Option<PathBuf> {
    known(&FOLDERID_Desktop)
}
pub fn public_desktop() -> Option<PathBuf> {
    known(&FOLDERID_PublicDesktop)
}
pub fn videos() -> Option<PathBuf> {
    known(&FOLDERID_Videos)
}
/// `C:\Windows`
pub fn windows() -> PathBuf {
    known(&FOLDERID_Windows).unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}
/// `C:\Windows\System32`
pub fn system32() -> PathBuf {
    known(&FOLDERID_System).unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"))
}

/// `%LOCALAPPDATA%\Soltex`: settings, journals and logs. The name never changes, so updates keep everything.
pub fn soltex_data() -> Option<PathBuf> {
    local_app_data().map(|root| root.join("Soltex"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_exist() {
        for folder in [local_app_data(), program_data(), program_files(), desktop(), Some(windows()), Some(system32())] {
            assert!(folder.is_some_and(|f| f.is_dir()));
        }
        assert!(soltex_data().is_some_and(|f| f.ends_with("Soltex")));
    }
}

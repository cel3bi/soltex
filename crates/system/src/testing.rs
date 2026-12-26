//! A folder of its own for every test.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) struct Folder(pub(crate) PathBuf);

impl Folder {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("soltex-system-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    pub(crate) fn write(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    /// Unlike other links, anybody may make one.
    pub(crate) fn junction(&self, link: &Path, target: &Path) {
        assert!(link.starts_with(&self.0) && target.starts_with(&self.0));
        const NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new(soltex_win::paths::system32().join("cmd.exe"));
        let made = command.args(["/c", "mklink", "/J"]).arg(link).arg(target).creation_flags(NO_WINDOW).output();
        assert!(made.unwrap().status.success());
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

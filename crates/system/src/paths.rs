//! The folders the security files live in, and moves that never replace anything.

use std::fs;
use std::io;
use std::path::{Path, PathBuf, absolute};

use soltex_win::wide;
use windows::Win32::Storage::FileSystem::{MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::core::PCWSTR;

use crate::outcome::invalid;

/// Creates the folder when needed. No part of its path may be a link: whatever it points to could be swapped later.
pub(crate) fn own_folder(path: &Path) -> io::Result<PathBuf> {
    let path = absolute(path)?;
    fs::create_dir_all(&path)?;
    for part in path.ancestors().filter(|part| part.parent().is_some()) {
        if fs::symlink_metadata(part)?.file_type().is_symlink() {
            return Err(invalid("Soltex's data folder is reached through a link, which isn't accepted."));
        }
    }
    Ok(path)
}

/// The full path of an existing file that isn't a link.
pub(crate) fn plain_file(path: &Path) -> io::Result<PathBuf> {
    let path = absolute(path)?;
    let kind = fs::symlink_metadata(&path)?.file_type();
    if kind.is_symlink() {
        Err(invalid("That is a link to a file. Choose the file itself."))
    } else if kind.is_file() {
        Ok(path)
    } else {
        Err(invalid("That is not a file."))
    }
}

/// Windows' file names don't care about capital letters.
pub(crate) fn is_inside(folder: &Path, path: &Path) -> bool {
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(folder))
}

/// Moves a file, to another drive as well, and fails if there is something at `to`.
pub(crate) fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_COPY_ALLOWED | MOVEFILE_WRITE_THROUGH) }
        .map_err(|_| io::Error::last_os_error())
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folder;

    #[test]
    fn a_move_never_replaces() {
        let folder = Folder::new();
        let (a, b) = (folder.write("a", b"one"), folder.write("b", b"two"));
        let error = move_new(&a, &b).unwrap_err();
        assert_eq!(crate::outcome::sentence(&error), "There is already a file with that name.");
        assert_eq!((fs::read(&a).unwrap(), fs::read(&b).unwrap()), (b"one".to_vec(), b"two".to_vec()));
        fs::remove_file(&b).unwrap();
        move_new(&a, &b).unwrap();
        assert!(!a.exists() && fs::read(&b).unwrap() == b"one");
    }

    #[test]
    fn inside_means_inside() {
        let folder = Path::new(r"C:\Data\Quarantine");
        assert!(is_inside(folder, Path::new(r"c:\data\QUARANTINE\files\x")));
        assert!(!is_inside(folder, Path::new(r"C:\Data\Quarantine2\x")));
        assert!(!is_inside(folder, Path::new(r"C:\Data")));
    }

    #[test]
    fn links_and_folders_are_not_plain_files() {
        let folder = Folder::new();
        let file = folder.write("a.txt", b"x");
        assert_eq!(plain_file(&file).unwrap(), file);
        assert!(plain_file(&folder.0).is_err() && plain_file(&folder.0.join("none")).is_err());
        // Making a link needs developer mode or administrator rights, which a build server has and a PC may not.
        let link = folder.0.join("link");
        if std::os::windows::fs::symlink_file(&file, &link).is_ok() {
            assert!(plain_file(&link).is_err());
        }
    }

    #[test]
    fn a_folder_behind_a_junction_is_refused() {
        let folder = Folder::new();
        let real = own_folder(&folder.0.join("real").join("inner")).unwrap();
        assert!(real.is_dir());
        let link = folder.0.join("link");
        folder.junction(&link, real.parent().unwrap());
        assert!(link.join("inner").is_dir());
        assert!(own_folder(&link.join("inner")).is_err() && own_folder(&link).is_err());
    }
}

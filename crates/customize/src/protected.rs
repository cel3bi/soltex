//! Files for a process with more rights than the folder's owner: the administrator helper.
//!
//! Its own state lives in a folder only administrators can change. In the user's own folder it opens every level relative
//! to the handle of the one above, without following links, and checks what it opened. Nothing is looked up by path again
//! after a check, so swapping a folder for a link at any moment can't send a read or write anywhere else.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};

use soltex_win::wide;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    FILE_WRITE_THROUGH, NTCREATEFILE_CREATE_DISPOSITION, NTCREATEFILE_CREATE_OPTIONS, NtCreateFile,
};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, HANDLE, HLOCAL, LocalFree, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_ACCESS_DENIED,
    STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SHARING_VIOLATION, UNICODE_STRING,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, DELETE, FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_NONE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TRAVERSE, FileDispositionInfo, GetFileInformationByHandle, READ_CONTROL, SYNCHRONIZE,
    SetFileInformationByHandle,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::core::{BOOL, PCWSTR, PWSTR};

/// Windows and administrators have full control, everyone else reads, nothing is inherited, and the owner gets no extra
/// rights (a policy can make the user's own account the owner of what the helper creates).
const FOLDER_SECURITY: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;OW)";

const ADMINISTRATORS: &str = "S-1-5-32-544";
const SYSTEM: &str = "S-1-5-18";
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// Rights to change a folder, its security or what is in it: write data, append, write extended attributes, delete
/// children, write attributes, delete, change permissions, take ownership, generic all and generic write.
const WRITE_RIGHTS: u32 = 0x5000_0000 | 0x000D_0000 | 0x0000_0156;

const ANY_SHARE: FILE_SHARE_MODE = FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0);

fn refused(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// Memory Windows allocated with `LocalAlloc`.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(Some(HLOCAL(self.0)));
        }
    }
}

/// The security described by `sddl`. It lives as long as the returned memory.
fn security(sddl: &str) -> io::Result<(PSECURITY_DESCRIPTOR, Local)> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let text = wide(sddl);
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(text.as_ptr()), SDDL_REVISION_1, &mut descriptor, None)?;
    }
    Ok((descriptor, Local(descriptor.0)))
}

/// Creates `path` and each missing folder between it and `trusted_base` (a folder Windows owns, such as ProgramData) so
/// that only administrators can change them, and checks every level. One that is a link is refused, and so is one that
/// another account could change, because what is in it can't be trusted. An empty one is made anew instead: another part
/// of Soltex may have created it with the permissions Windows gives by default.
pub(crate) fn administrator_folder(trusted_base: &Path, path: &Path) -> io::Result<PathBuf> {
    let (root, parts) = below(trusted_base, path)?;
    let mut current = root;
    for part in parts {
        current.push(part);
        create_folder(&current)?;
        if is_administrators_only(&current)? {
            continue;
        }
        // Only ever removes an empty folder.
        if fs::remove_dir(&current).is_ok() {
            create_folder(&current)?;
            if is_administrators_only(&current)? {
                continue;
            }
        }
        let path = current.display();
        return Err(refused(format!(
            "{path} can be changed by accounts other than administrators, so the administrator helper will not use it. Delete the folder and try again."
        )));
    }
    Ok(current)
}

/// Creates one folder for administrators only. One that is already there stays as it is.
fn create_folder(path: &Path) -> io::Result<()> {
    let (descriptor, _memory) = security(FOLDER_SECURITY)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let name = wide(path);
    match unsafe { CreateDirectoryW(PCWSTR(name.as_ptr()), Some(&attributes)) } {
        Err(error) if error.code() != ERROR_ALREADY_EXISTS.to_hresult() => Err(error.into()),
        _ => Ok(()),
    }
}

/// Fails when the folder is missing or a link; `false` when an account other than administrators and Windows can change
/// it.
fn is_administrators_only(path: &Path) -> io::Result<bool> {
    let folder = open_folder(path, READ_CONTROL.0)?;
    if !is_real_folder(&folder)? {
        return Err(refused(format!("{} is missing or redirected, so the administrator helper will not use it.", path.display())));
    }
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        GetSecurityInfo(HANDLE(folder.as_raw_handle()), SE_FILE_OBJECT, what, None, None, None, None, Some(&mut descriptor)).ok()?;
    }
    let _memory = Local(descriptor.0);
    Ok(unsafe { administrators_only(descriptor) })
}

/// Administrators or Windows own it, and no one else may change it or what is created in it.
///
/// # Safety
/// `descriptor` must be a valid security descriptor.
unsafe fn administrators_only(descriptor: PSECURITY_DESCRIPTOR) -> bool {
    let (mut owner, mut present, mut defaulted) = (PSID::default(), BOOL::default(), BOOL::default());
    let mut acl: *mut ACL = std::ptr::null_mut();
    unsafe {
        if GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted).is_err()
            || GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted).is_err()
            || !is_trusted(owner)
            // Without a list, everyone may do everything.
            || !present.as_bool()
            || acl.is_null()
        {
            return false;
        }
        (0..u32::from((*acl).AceCount)).all(|index| {
            let mut ace = std::ptr::null_mut();
            if GetAce(acl, index, &mut ace).is_err() {
                return false;
            }
            match (*ace.cast::<ACE_HEADER>()).AceType {
                // Allowed. Inherit-only entries (such as CREATOR OWNER) count too.
                0 => {
                    let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                    (*ace).Mask & WRITE_RIGHTS == 0 || is_trusted(PSID((&raw mut (*ace).SidStart).cast()))
                }
                // Denied, in its plain, object and callback forms.
                1 | 6 | 10 | 12 => true,
                _ => false,
            }
        })
    }
}

/// # Safety
/// `sid` must be null or a valid SID.
unsafe fn is_trusted(sid: PSID) -> bool {
    let mut text = PWSTR::null();
    if sid.is_invalid() || unsafe { ConvertSidToStringSidW(sid, &mut text) }.is_err() {
        return false;
    }
    let _memory = Local(text.0.cast());
    unsafe { text.to_string() }.is_ok_and(|sid| [ADMINISTRATORS, SYSTEM, TRUSTED_INSTALLER].contains(&sid.as_str()))
}

/// `root` as a full path, and the names that lead from it to `path`.
fn below(root: &Path, path: &Path) -> io::Result<(PathBuf, Vec<String>)> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    let text =
        |path: &Path| std::path::absolute(path)?.into_os_string().into_string().map_err(|_| invalid("The path is not valid.".into()));
    let (root, full) = (text(root)?, text(path)?);
    let root = root.trim_end_matches('\\');
    let inside =
        full.get(..root.len()).filter(|start| start.eq_ignore_ascii_case(root)).and_then(|_| full[root.len()..].strip_prefix('\\'));
    let Some(inside) = inside else { return Err(invalid(format!("{full} is outside {root}."))) };
    let parts: Vec<String> = inside.split('\\').map(str::to_owned).collect();
    // A colon would name another stream of a file.
    if parts.iter().any(|part| part.is_empty() || part.contains(':')) {
        return Err(invalid(format!("{full} is not a file inside {root}.")));
    }
    Ok((root.into(), parts))
}

fn open_folder(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode((FILE_TRAVERSE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).0 | access)
        .share_mode(ANY_SHARE.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)
}

fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information) }?;
    Ok(information)
}

fn is_real_folder(file: &File) -> io::Result<bool> {
    let attributes = information(file)?.dwFileAttributes;
    Ok(attributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) == FILE_ATTRIBUTE_DIRECTORY.0)
}

/// The folder that holds `path`, reached from `root` one checked level at a time, and the file's name.
fn folder_of(root: &Path, path: &Path) -> io::Result<(File, String)> {
    let (root, mut parts) = below(root, path)?;
    let name = parts.pop().unwrap_or_default();
    let real = |folder: File, name: &str| {
        if is_real_folder(&folder)? {
            return Ok(folder);
        }
        Err(refused(format!("{name} is redirected, so the administrator helper will not use it.")))
    };
    let mut folder = real(open_folder(&root, 0)?, &root.to_string_lossy())?;
    for part in parts {
        let access = FILE_TRAVERSE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        folder = real(open_in(&folder, &part, access, ANY_SHARE, FILE_OPEN, FILE_DIRECTORY_FILE)?, &part)?;
    }
    Ok((folder, name))
}

/// Opens or creates `name` in an open folder, without following a link at that name.
fn open_in(
    folder: &File,
    name: &str,
    access: FILE_ACCESS_RIGHTS,
    share: FILE_SHARE_MODE,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
    options: NTCREATEFILE_CREATE_OPTIONS,
) -> io::Result<File> {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    let length = u16::try_from(units.len() * 2).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "The file name is too long."))?;
    let unicode = UNICODE_STRING { Length: length, MaximumLength: length, Buffer: PWSTR(units.as_mut_ptr()) };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: HANDLE(folder.as_raw_handle()),
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let (mut opened, mut status) = (HANDLE::default(), IO_STATUS_BLOCK::default());
    let options = options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT;
    let result = unsafe {
        NtCreateFile(&mut opened, access, &attributes, &mut status, None, FILE_ATTRIBUTE_NORMAL, share, disposition, options, None, 0)
    };
    if result.is_ok() {
        return Ok(unsafe { File::from_raw_handle(opened.0) });
    }
    let (kind, message) = match result {
        STATUS_OBJECT_NAME_NOT_FOUND => (io::ErrorKind::NotFound, format!("{name} was not found.")),
        STATUS_OBJECT_PATH_NOT_FOUND => (io::ErrorKind::NotFound, format!("The folder of {name} was not found.")),
        STATUS_ACCESS_DENIED => (io::ErrorKind::PermissionDenied, format!("Access to {name} was denied.")),
        STATUS_OBJECT_NAME_COLLISION => (io::ErrorKind::AlreadyExists, format!("{name} already exists.")),
        STATUS_SHARING_VIOLATION => (io::ErrorKind::ResourceBusy, format!("{name} is in use.")),
        other => return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(other) } as i32)),
    };
    Err(io::Error::new(kind, message))
}

/// Reads a plain file at exactly `path` inside `root`, of at most `limit` bytes.
pub(crate) fn read(root: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let (folder, name) = folder_of(root, path)?;
    let file = open_in(&folder, &name, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE)?;
    let found = information(&file)?;
    // A second hard link could be a protected file under another name.
    if found.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 || found.nNumberOfLinks != 1 {
        return Err(refused(format!("{name} is a link, so it was not read.")));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name} is too large.")));
    }
    Ok(bytes)
}

/// Writes a new file at exactly `path` inside `root`. Whatever has that name goes first; a link is removed itself, never
/// what it points to.
pub(crate) fn write_new(root: &Path, path: &Path, contents: &[u8]) -> io::Result<()> {
    let (folder, name) = folder_of(root, path)?;
    match open_in(&folder, &name, DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE, ANY_SHARE, FILE_OPEN, FILE_NON_DIRECTORY_FILE) {
        Ok(existing) => {
            let delete = FILE_DISPOSITION_INFO { DeleteFile: 1 };
            let (data, size) = ((&raw const delete).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32);
            unsafe { SetFileInformationByHandle(HANDLE(existing.as_raw_handle()), FileDispositionInfo, data, size) }?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let options = FILE_NON_DIRECTORY_FILE | FILE_WRITE_THROUGH;
    let mut file = open_in(&folder, &name, FILE_GENERIC_WRITE, FILE_SHARE_NONE, FILE_CREATE, options)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use windows::Win32::Foundation::ERROR_INVALID_OWNER;

    use super::*;
    use crate::testing::TempFolder;

    fn only_administrators(sddl: &str) -> bool {
        let (descriptor, _memory) = security(sddl).unwrap();
        unsafe { administrators_only(descriptor) }
    }

    #[test]
    fn a_folder_others_can_change_is_refused() {
        assert!(only_administrators(FOLDER_SECURITY));
        // Users create files; whoever creates something inside controls it, twice; others change its permissions; a
        // conditional entry.
        for extra in ["(A;;0x2;;;BU)", "(A;OICIIO;FA;;;CO)", "(A;OICIIO;GA;;;CO)", "(A;;WD;;;AU)", "(XA;;FA;;;WD;(1==1))"] {
            assert!(!only_administrators(&format!("{FOLDER_SECURITY}{extra}")), "{extra}");
        }
        assert!(only_administrators(&format!("{FOLDER_SECURITY}(A;;0x1200a9;;;WD)")), "reading is fine");
        assert!(only_administrators("O:SYD:P(D;;FA;;;WD)(A;;FA;;;SY)"));
        assert!(!only_administrators("O:BUD:P(A;;FA;;;SY)"), "owned by others");
        assert!(!only_administrators("O:BA"), "without a list everyone may do everything");
        assert!(!only_administrators("O:BAD:NO_ACCESS_CONTROL"));
    }

    #[test]
    fn folders_of_this_account_are_refused() {
        let folder = TempFolder::new();
        let (base, loose) = (folder.join(""), folder.join("loose"));
        fs::create_dir_all(loose.join("inner")).unwrap();
        fs::write(loose.join("kept.txt"), "keep").unwrap();
        for path in [&loose, &loose.join("inner")] {
            let error = administrator_folder(&base, path).unwrap_err();
            assert!(error.to_string().contains("can be changed by accounts other than administrators"), "{error}");
        }
        assert_eq!(fs::read_to_string(loose.join("kept.txt")).unwrap(), "keep");
        assert!(loose.join("inner").exists());
        let elsewhere = std::env::temp_dir().join("soltex-elsewhere");
        assert_eq!(administrator_folder(&base, &elsewhere).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(!elsewhere.exists());
    }

    /// Only an administrator can finish this, so elsewhere it ends where Windows refuses to make administrators the owner.
    #[test]
    fn an_empty_folder_is_made_anew() {
        let folder = TempFolder::new();
        let empty = folder.join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(!is_administrators_only(&empty).unwrap());
        match administrator_folder(&folder.join(""), &empty) {
            Ok(path) => assert!(path == empty && is_administrators_only(&empty).unwrap()),
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(ERROR_INVALID_OWNER.0.cast_signed()), "{error}");
                assert!(!empty.exists());
            }
        }
    }

    #[test]
    fn a_redirected_folder_is_refused_and_left_alone() {
        let folder = TempFolder::new();
        let (target, junction) = (folder.join("target"), folder.join("junction"));
        fs::create_dir(&target).unwrap();
        mklink("/J", &junction, &target);
        let error = administrator_folder(&folder.join(""), &junction.join("System")).unwrap_err();
        assert!(error.to_string().contains("is missing or redirected"), "{error}");
        assert!(junction.symlink_metadata().is_ok() && fs::read_dir(&target).unwrap().next().is_none());
        fs::remove_dir(&junction).unwrap();
    }

    fn mklink(kind: &str, link: &Path, target: &Path) {
        let output = Command::new("cmd").args(["/d", "/c", "mklink", kind]).args([link, target]).output().unwrap();
        assert!(output.status.success(), "mklink {kind} failed");
    }

    fn text(root: &Path, path: &Path) -> io::Result<String> {
        read(root, path, 100).map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn plain_files_are_read_and_replaced() {
        let folder = TempFolder::new();
        let root = folder.join("");
        fs::create_dir(folder.join("inner")).unwrap();
        let path = folder.join(r"inner\result.json");
        assert_eq!(text(&root, &path).unwrap_err().kind(), io::ErrorKind::NotFound);
        write_new(&root, &path, b"one").unwrap();
        write_new(&root, &path, b"two").unwrap();
        assert_eq!(text(&root, &path).unwrap(), "two");
        assert_eq!(read(&root, &path, 2).unwrap_err().kind(), io::ErrorKind::InvalidData);
        for outside in [folder.join(r"..\x.json"), folder.join("inner:x"), folder.join("result.json:x")] {
            assert_eq!(text(&root, &outside).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{}", outside.display());
        }
    }

    #[test]
    fn links_are_never_followed() {
        let folder = TempFolder::new();
        let root = folder.join("");
        let (kept, link) = (folder.join("protected.txt"), folder.join("link.json"));
        fs::write(&kept, "keep").unwrap();
        mklink("/H", &link, &kept);
        assert_eq!(text(&root, &link).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        write_new(&root, &link, b"new").unwrap();
        assert_eq!((fs::read_to_string(&kept).unwrap(), fs::read_to_string(&link).unwrap()), ("keep".into(), "new".into()));

        let (target, junction) = (folder.join("target"), folder.join("junction"));
        fs::create_dir_all(target.join("inner")).unwrap();
        fs::write(target.join("request.json"), "{}").unwrap();
        fs::write(target.join(r"inner\request.json"), "inner").unwrap();
        mklink("/J", &junction, &target);
        let refused = |result: io::Result<()>| assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        refused(text(&root, &junction.join("request.json")).map(drop));
        refused(write_new(&root, &junction.join("result.json"), b"x"));
        refused(write_new(&root, &junction.join("request.json"), b"x"));
        assert!(!target.join("result.json").exists());
        assert_eq!(fs::read_to_string(target.join("request.json")).unwrap(), "{}");
        refused(text(&junction, &junction.join("request.json")).map(drop));
        // Above the root Windows may redirect, as it does for packaged apps; only where the root really is counts.
        let inner = junction.join("inner");
        assert_eq!(text(&inner, &inner.join("request.json")).unwrap(), "inner");
        fs::remove_dir(&junction).unwrap();
    }
}

//! The items of a group: reading its folder or list, their pictures, and opening them. Any of this can wait for a slow
//! disk or a share that is gone, so it runs on threads that end with their job, never on the one with the windows.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use soltex_win::wide;
use windows::Win32::Foundation::{HANDLE, SIZE};
use windows::Win32::Globalization::{COMPARE_STRING_FLAGS, CompareStringEx, NORM_IGNORECASE, SORT_DIGITSASNUMBERS};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits, GetObjectW,
    HBITMAP,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    ILCreateFromPathW, ILFree, IShellItemImageFactory, SEE_MASK_NOASYNC, SHCreateItemFromParsingName, SHELLEXECUTEINFOW,
    SHOpenFolderAndSelectItems, SIIGBF_ICONONLY, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HRESULT, PCWSTR};

use crate::model::MAXIMUM_ITEMS;
use crate::paint::Icon;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub path: String,
    pub folder: bool,
    /// When it was last written, in Windows' own count: its picture may have changed since.
    pub written: u64,
}

/// Why a folder shows nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    Missing,
    Refused,
}

/// What a group shows, or why it can't.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Contents {
    pub entries: Vec<Entry>,
    /// The folder has more than are shown.
    pub more: bool,
    pub trouble: Option<Trouble>,
}

impl Contents {
    fn trouble(trouble: Trouble) -> Self {
        Self { trouble: Some(trouble), ..Self::default() }
    }
}

/// The folder's visible entries, folders first, by name.
pub(crate) fn read_folder(folder: &str) -> Contents {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Contents::trouble(Trouble::Refused),
        Err(_) => return Contents::trouble(Trouble::Missing),
    };
    const UNSEEN: u32 = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
    let mut found: Vec<(Vec<u16>, Entry)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let about = entry.metadata().ok()?;
            let path = entry.path().into_os_string().into_string().ok()?;
            let folder = about.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            let shown = about.file_attributes() & UNSEEN == 0;
            let entry =
                (entry.file_name().to_string_lossy().encode_utf16().collect(), Entry { path, folder, written: about.last_write_time() });
            shown.then_some(entry)
        })
        .collect();
    found.sort_by(|(a, x), (b, y)| y.folder.cmp(&x.folder).then_with(|| by_name(a, b)));
    let more = found.len() > MAXIMUM_ITEMS;
    Contents { entries: found.into_iter().take(MAXIMUM_ITEMS).map(|(_, entry)| entry).collect(), more, trouble: None }
}

/// The items of a list that exist.
pub(crate) fn read_list(items: &[String]) -> Contents {
    let entries = items.iter().filter_map(|path| {
        let about = fs::metadata(path).or_else(|_| fs::symlink_metadata(path)).ok()?;
        Some(Entry { path: path.clone(), folder: about.is_dir(), written: about.last_write_time() })
    });
    Contents { entries: entries.take(MAXIMUM_ITEMS).collect(), ..Contents::default() }
}

/// The person's own alphabet, with numbers in counting order, as File Explorer sorts.
fn by_name(a: &[u16], b: &[u16]) -> Ordering {
    let flags = COMPARE_STRING_FLAGS(NORM_IGNORECASE.0 | SORT_DIGITSASNUMBERS.0);
    match unsafe { CompareStringEx(PCWSTR::null(), flags, a, b, None, None, None) }.0 {
        1 => Ordering::Less,
        3 => Ordering::Greater,
        2 => a.cmp(b),
        _ => a.cmp(b),
    }
}

/// The name under an item: without the ending for shortcuts, as on the desktop.
pub(crate) fn label(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let name = trimmed.rsplit(['\\', '/']).next().filter(|name| !name.is_empty()).unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, end)) if !stem.is_empty() && (end.eq_ignore_ascii_case("lnk") || end.eq_ignore_ascii_case("url")) => stem.to_owned(),
        _ => name.to_owned(),
    }
}

/// Tells when names in a folder change. Costs a handle and nothing else.
#[derive(Debug)]
pub(crate) struct Watch(HANDLE);

// A handle of the process, not of a thread.
unsafe impl Send for Watch {}

impl Watch {
    pub fn new(folder: &str) -> Option<Self> {
        let names = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
        unsafe { FindFirstChangeNotificationW(PCWSTR(wide(folder).as_ptr()), false, names) }.ok().map(Self)
    }

    /// Signalled after a change, until [`Self::again`]. Changes in between are not lost.
    pub fn handle(&self) -> HANDLE {
        self.0
    }

    /// Waits for the next change; `false` when the folder can no longer be watched.
    pub fn again(&self) -> bool {
        unsafe { FindNextChangeNotification(self.0) }.is_ok()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = FindCloseChangeNotification(self.0);
        }
    }
}

/// Turns a burst of changes into few readings: one soon after the first change, then at most one every two seconds.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Settle {
    due: Option<Instant>,
    last: Option<Instant>,
}

impl Settle {
    const SOON: Duration = Duration::from_millis(300);
    const APART: Duration = Duration::from_secs(2);

    pub fn changed(&mut self, now: Instant) {
        let earliest = self.last.map_or(now, |last| last + Self::APART);
        self.due.get_or_insert((now + Self::SOON).max(earliest));
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// Whether it is time to read.
    pub fn take(&mut self, now: Instant) -> bool {
        let due = self.due.is_some_and(|due| due <= now);
        if due {
            *self = Self { due: None, last: Some(now) };
        }
        due
    }
}

/// Pictures by path, with when the file was last written as they were made.
pub(crate) type Icons = HashMap<String, (u64, Arc<Icon>)>;

/// One reading of a group.
pub(crate) struct Job {
    pub folder: Option<String>,
    pub items: Vec<String>,
    /// Size of the pictures.
    pub pixels: u32,
    /// Pictures already there. Their size is `pixels`.
    pub known: Icons,
    /// Whether to watch the folder from now on.
    pub watch: bool,
}

pub(crate) enum Loaded {
    Contents(Contents, Option<Watch>),
    Icons(Vec<(String, (u64, Arc<Icon>))>),
}

/// Reads a group and hands over first its entries, then their pictures as they are ready. `deliver` says whether
/// anyone still wants them.
pub(crate) fn load(job: Job, deliver: impl Fn(Loaded) -> bool) {
    // Watched first, so nothing that changes during the reading is missed.
    let watch = job.folder.as_deref().filter(|_| job.watch).and_then(Watch::new);
    let contents = match &job.folder {
        Some(folder) => read_folder(folder),
        None => read_list(&job.items),
    };
    // A folder that can't be read is looked for again later. Holding on to it would keep a deleted one half alive.
    let watch = watch.filter(|_| contents.trouble.is_none());
    let known = |entry: &&Entry| job.known.get(&entry.path).is_some_and(|(written, _)| *written == entry.written);
    let wanted: Vec<Entry> = contents.entries.iter().filter(|entry| !known(entry)).cloned().collect();
    if !deliver(Loaded::Contents(contents, watch)) || wanted.is_empty() {
        return;
    }
    let _com = Com::new();
    // For all of them together, so one stuck picture can't hold up the group.
    let until = Instant::now() + PATIENCE;
    // Files of a kind share one picture.
    let mut kinds: HashSet<Arc<Icon>> = job.known.into_values().map(|(_, icon)| icon).collect();
    let mut batch = Vec::new();
    let mut sent = Instant::now();
    for Entry { path, written, .. } in wanted {
        if let Some(icon) = icon(&path, job.pixels, until) {
            let icon = match kinds.get(&icon) {
                Some(same) => same.clone(),
                None => {
                    let icon = Arc::new(icon);
                    kinds.insert(icon.clone());
                    icon
                }
            };
            batch.push((path, (written, icon)));
        }
        if sent.elapsed() > Duration::from_millis(100) && !batch.is_empty() {
            if !deliver(Loaded::Icons(std::mem::take(&mut batch))) {
                return;
            }
            sent = Instant::now();
        }
    }
    if !batch.is_empty() {
        deliver(Loaded::Icons(batch));
    }
}

/// The shell wants a thread that says how it uses COM.
struct Com(bool);

impl Com {
    fn new() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// The icon File Explorer shows for a file, folder or shortcut, `size` pixels wide and high; `None` when there is none,
/// such as for a path that doesn't exist. Works on any thread, which needs no preparation. Slow: call from a worker
/// thread, as it waits for the disk and for whatever draws icons in Explorer.
pub fn icon_of(path: &str, size: u32) -> Option<Icon> {
    let _com = Com::new();
    icon(path, size, Instant::now() + PATIENCE)
}

/// How long an icon that Windows says is on its way may take.
const PATIENCE: Duration = Duration::from_secs(5);
/// "The data necessary to complete this operation is not yet available."
const E_PENDING: HRESULT = HRESULT(0x8000_000A_u32 as i32);

/// Needs COM on this thread.
fn icon(path: &str, size: u32, until: Instant) -> Option<Icon> {
    // Windows takes no name at all for the desktop itself.
    if path.trim().is_empty() {
        return None;
    }
    // What Windows keeps icons for; its loader takes no zero.
    let size = size.clamp(1, 256);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide(path).as_ptr()), None).ok()?;
        // The first time a program asks, Windows may still be opening its store of icons, and says so.
        let bitmap = loop {
            match factory.GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_ICONONLY) {
                Ok(bitmap) => break bitmap,
                Err(error) if error.code() == E_PENDING && Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => return None,
            }
        };
        let icon = pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        icon
    }
}

/// The pixels of a 32-bit bitmap, top row first, in the middle of a square.
fn pixels(bitmap: HBITMAP) -> Option<Icon> {
    unsafe {
        let mut about = BITMAP::default();
        if GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&raw mut about).cast())) == 0 {
            return None;
        }
        let (width, height) = (u32::try_from(about.bmWidth).ok()?, about.bmHeight.unsigned_abs());
        if width == 0 || height == 0 || width > 1024 || height > 1024 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let screen = CreateCompatibleDC(None);
        let lines = GetDIBits(screen, bitmap, 0, height, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(screen);
        if lines == 0 {
            return None;
        }
        // A picture without any opacity is an old one that has none, not an invisible one.
        if pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
            pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel[3] = 255);
        }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let most = pixel[3];
            pixel[..3].iter_mut().for_each(|part| *part = (*part).min(most));
        }
        if width == height {
            return Some(Icon { size: width, pixels });
        }
        let size = width.max(height);
        let (left, top) = ((size - width) / 2, (size - height) / 2);
        let mut square = vec![0_u8; (size * size * 4) as usize];
        for row in 0..height {
            let from = (row * width * 4) as usize;
            let to = (((top + row) * size + left) * 4) as usize;
            square[to..to + (width * 4) as usize].copy_from_slice(&pixels[from..from + (width * 4) as usize]);
        }
        Some(Icon { size, pixels: square })
    }
}

fn on_a_thread(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
        let _com = Com::new();
        work();
    });
}

/// Opens an item as a double-click on the desktop does. Windows itself says so when it can't.
pub(crate) fn open(path: &str) {
    let path = path.to_owned();
    on_a_thread("Open", move || unsafe {
        let folder = Path::new(&path).parent().map(wide);
        let file = wide(&path);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // This thread ends right after.
            fMask: SEE_MASK_NOASYNC,
            lpFile: PCWSTR(file.as_ptr()),
            lpDirectory: folder.as_ref().map_or(PCWSTR::null(), |folder| PCWSTR(folder.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
    });
}

/// Opens the folder an item is in, with the item selected.
pub(crate) fn show_in_folder(path: &str) {
    let path = path.to_owned();
    on_a_thread("Open file location", move || unsafe {
        let item = ILCreateFromPathW(PCWSTR(wide(&path).as_ptr()));
        if !item.is_null() {
            let _ = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering as Order};
    use std::sync::mpsc;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::Storage::FileSystem::SetFileAttributesW;
    use windows::Win32::System::Threading::WaitForSingleObject;

    /// A folder of its own for one test, removed after it.
    pub(crate) struct Folder(pub PathBuf);

    impl Folder {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!("soltex-desktop-{}-{}", std::process::id(), NEXT.fetch_add(1, Order::Relaxed)));
            fs::create_dir_all(&path).unwrap();
            // The temporary folder can have a short name, like RUNNER~1, and Windows answers with the long one.
            let long = fs::canonicalize(&path).unwrap();
            Self(PathBuf::from(long.to_string_lossy().trim_start_matches(r"\\?\")))
        }
        pub fn file(&self, name: &str) -> String {
            let path = self.0.join(name);
            fs::write(&path, name).unwrap();
            path.to_string_lossy().into_owned()
        }
        pub fn text(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(contents: &Contents) -> Vec<String> {
        contents.entries.iter().map(|entry| label(&entry.path)).collect()
    }

    #[test]
    fn folders_come_first_and_hidden_files_never() {
        let folder = Folder::new();
        for name in ["b10.txt", "B2.txt", "a.lnk", "hidden.txt"] {
            folder.file(name);
        }
        fs::create_dir(folder.0.join("Sub")).unwrap();
        unsafe { SetFileAttributesW(PCWSTR(wide(folder.0.join("hidden.txt")).as_ptr()), FILE_ATTRIBUTE_HIDDEN) }.unwrap();
        let contents = read_folder(&folder.text());
        assert_eq!(names(&contents), ["Sub", "a", "B2.txt", "b10.txt"]);
        assert!(contents.entries[0].folder && !contents.entries[1].folder && !contents.more);

        let missing = folder.0.join("gone").to_string_lossy().into_owned();
        assert_eq!(read_folder(&missing), Contents::trouble(Trouble::Missing));
        let (sub, file) = (folder.0.join("Sub").to_string_lossy().into_owned(), folder.0.join("b10.txt").to_string_lossy().into_owned());
        let list = read_list(&[file.clone(), missing, sub.clone()]);
        let list: Vec<(String, bool)> = list.entries.into_iter().map(|entry| (entry.path, entry.folder)).collect();
        assert_eq!(list, [(file, false), (sub, true)], "in the person's own order");
    }

    #[test]
    fn any_thread_gets_an_icon() {
        let folder = Folder::new();
        let file = folder.file("a.txt");
        for size in [16, 24, 48, 256] {
            let (path, directory) = (file.clone(), folder.text());
            // A plain thread, which knows nothing of COM.
            let (one, other) = std::thread::spawn(move || (icon_of(&path, size), icon_of(&directory, size))).join().unwrap();
            for icon in [one.unwrap(), other.unwrap()] {
                assert_eq!((icon.size, icon.pixels.len()), (size, (size * size * 4) as usize));
                assert!(icon.pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
                assert!(
                    icon.pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[..3].iter().all(|part| *part <= pixel[3])),
                    "premultiplied"
                );
            }
        }
        assert_eq!(icon_of(&folder.0.join("none").to_string_lossy(), 32), None);
        assert_eq!(icon_of("", 32), None);
        assert!(icon_of(&file, 0).is_some_and(|icon| icon.size == 1));
    }

    #[test]
    fn labels_are_file_names() {
        for (path, text) in [
            (r"C:\a\Game.lnk", "Game"),
            (r"C:\a\Site.URL", "Site"),
            (r"C:\a\notes.txt", "notes.txt"),
            (r"C:\a\Folder\", "Folder"),
            (r"C:\", "C:"),
            (r"C:\a\.lnk", ".lnk"),
            (r"\\server\share", "share"),
        ] {
            assert_eq!(label(path), text);
        }
    }

    #[test]
    fn a_burst_is_read_a_few_times_at_most() {
        let start = Instant::now();
        let at = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut settle = Settle::default();
        assert!(!settle.take(at(0)) && settle.due().is_none());
        settle.changed(at(0));
        settle.changed(at(200));
        assert!(!settle.take(at(299)));
        assert!(settle.take(at(300)) && !settle.take(at(301)));
        // Changes that never stop are still shown, every two seconds.
        settle.changed(at(310));
        assert_eq!(settle.due(), Some(at(2300)));
        assert!(settle.take(at(2300)));
        settle.changed(at(60_000));
        assert_eq!(settle.due(), Some(at(60_300)));
    }

    #[test]
    fn a_reading_brings_entries_then_pictures_and_watches() {
        let folder = Folder::new();
        for index in 0..5 {
            folder.file(&format!("{index}.txt"));
        }
        let job = |known: Icons| Job { folder: Some(folder.text()), items: vec![], pixels: 48, known, watch: true };
        let (send, receive) = mpsc::channel();
        load(job(HashMap::new()), |loaded| send.send(loaded).is_ok());
        drop(send);
        let Ok(Loaded::Contents(contents, Some(watch))) = receive.recv() else { panic!("entries first") };
        assert_eq!(contents.entries.len(), 5);
        let icons: Vec<(String, (u64, Arc<Icon>))> = receive
            .iter()
            .flat_map(|loaded| if let Loaded::Icons(icons) = loaded { icons } else { panic!("then only pictures") })
            .collect();
        assert_eq!(icons.len(), 5);
        assert!(
            icons
                .iter()
                .all(|(_, (_, icon))| icon.size == 48 && icon.pixels.len() == 48 * 48 * 4 && icon.pixels.iter().any(|part| *part != 0))
        );
        assert!(icons.iter().all(|(_, (_, icon))| Arc::ptr_eq(icon, &icons[0].1.1)), "one picture for five text files");

        // What is there already is not asked for again, and nobody waits for a stale reading.
        let mut calls = 0;
        let count = std::cell::RefCell::new(&mut calls);
        let mut known: Icons = icons.into_iter().collect();
        load(job(known.clone()), |_| {
            **count.borrow_mut() += 1;
            true
        });
        load(job(HashMap::new()), |_| {
            **count.borrow_mut() += 1;
            false
        });
        // A file written since then may look different.
        known.values_mut().next().unwrap().0 -= 1;
        load(job(known), |_| {
            **count.borrow_mut() += 1;
            true
        });
        assert_eq!(calls, 4);

        let signalled = |wait| unsafe { WaitForSingleObject(watch.handle(), wait) } == WAIT_OBJECT_0;
        assert!(!signalled(0));
        folder.file("new.txt");
        assert!(signalled(5000));
        // One write can count more than once.
        while signalled(50) {
            assert!(watch.again());
        }
        fs::remove_file(folder.0.join("new.txt")).unwrap();
        assert!(signalled(5000));
    }

    #[test]
    fn a_folder_with_too_many_files_shows_the_first() {
        let folder = Folder::new();
        for index in 0..MAXIMUM_ITEMS + 5 {
            folder.file(&format!("f{index}"));
        }
        let contents = read_folder(&folder.text());
        assert!(contents.more && contents.entries.len() == MAXIMUM_ITEMS);
        assert_eq!(label(&contents.entries[199].path), "f199");
    }
}

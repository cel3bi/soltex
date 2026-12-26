//! Watches the imports folder and has every new or changed file in it checked once nothing writes to it any more.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use soltex_win::wide;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

use crate::assess::worth_checking;
use crate::outcome::Cancel;
use crate::worker::Worker;

/// A file is done when it stayed the same for this long.
const QUIET: Duration = Duration::from_millis(750);
/// Between tries to find a folder that was removed.
const RETRY: Duration = Duration::from_secs(5);
/// The folder is for a handful of files; anything beyond this isn't looked at.
const MOST: usize = 20_000;

/// Checks one file, and says `false` when something still uses it and it should be tried again.
pub(crate) type Check = Box<dyn Fn(&Path, &Cancel) -> bool + Send>;

pub(crate) struct ImportWatch {
    stop: Arc<Event>,
    cancel: Cancel,
    worker: Worker,
}

impl ImportWatch {
    /// Files that are there already count as known.
    pub(crate) fn start(folder: PathBuf, check: Check) -> Option<Self> {
        Self::with(folder, check, QUIET, RETRY)
    }

    fn with(folder: PathBuf, check: Check, quiet: Duration, retry: Duration) -> Option<Self> {
        let stop = Arc::new(Event::new()?);
        let cancel = Cancel::new();
        let mut watcher = Watcher { files: Files::new(quiet), folder, check, stop: stop.clone(), cancel: cancel.clone(), quiet, retry };
        // Before the thread starts, so that nothing copied in right after this counts as old.
        watcher.files.know(&watcher.folder);
        let worker = Worker::spawn("imports", move || watcher.run());
        Some(Self { stop, cancel, worker })
    }
}

impl Drop for ImportWatch {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.stop.set();
        self.worker.finish();
    }
}

struct Event(HANDLE);

// SAFETY: an event may be used from every thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Option<Self> {
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok().map(Self)
    }
    fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Signalled when anything in the folder or below it changes.
struct Changes(HANDLE);

impl Changes {
    fn of(folder: &Path) -> Option<Self> {
        let path = wide(folder);
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        unsafe { FindFirstChangeNotificationW(PCWSTR(path.as_ptr()), true, filter) }.ok().map(Self)
    }
    /// `false` when the folder is gone.
    fn again(&self) -> bool {
        unsafe { FindNextChangeNotification(self.0) }.is_ok()
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        unsafe {
            let _ = FindCloseChangeNotification(self.0);
        }
    }
}

struct Watcher {
    files: Files,
    folder: PathBuf,
    check: Check,
    stop: Arc<Event>,
    cancel: Cancel,
    quiet: Duration,
    retry: Duration,
}

impl Watcher {
    fn run(&mut self) {
        while !self.cancel.cancelled() {
            // What changed before the watching began, or while the folder was away, is found by looking.
            if let Some(changes) = Changes::of(&self.folder) {
                self.follow(&changes);
            }
            self.wait(None, Some(self.retry));
        }
    }

    /// Until the folder is gone or it is time to stop.
    fn follow(&mut self, changes: &Changes) {
        let mut next = Some(Instant::now());
        loop {
            let wait = next.map(|next| next.saturating_duration_since(Instant::now()));
            let changed = self.wait(Some(changes), wait);
            if self.cancel.cancelled() {
                return;
            }
            if changed {
                if !changes.again() || !self.folder.is_dir() {
                    return;
                }
                // Not put off again by every further change, or a busy folder would never be looked at.
                next = next.or(Some(Instant::now() + self.quiet));
                continue;
            }
            for path in self.files.settled(&self.folder, Instant::now()) {
                if self.cancel.cancelled() {
                    return;
                }
                let done = (self.check)(&path, &self.cancel);
                self.files.checked(&path, done, Instant::now());
            }
            next = self.files.next();
        }
    }

    /// `true` when the folder changed, `false` when the time is up or it should stop.
    fn wait(&self, changes: Option<&Changes>, time: Option<Duration>) -> bool {
        // Rounded up, or the last part of a millisecond would be spent spinning.
        let time = time.map_or(INFINITE, |time| time.as_micros().div_ceil(1_000).min(u128::from(INFINITE - 1)) as u32);
        let handles = [self.stop.0, changes.map_or(self.stop.0, |changes| changes.0)];
        let handles = if changes.is_some() { &handles[..] } else { &handles[..1] };
        let result = unsafe { WaitForMultipleObjects(handles, false, time) };
        result.0 == WAIT_OBJECT_0.0 + 1
    }
}

/// Tells one state of a file from another.
type Mark = (u64, Option<SystemTime>, Option<SystemTime>);

struct Waiting {
    mark: Mark,
    /// When to look again.
    due: Instant,
    tries: u32,
}

struct Files {
    quiet: Duration,
    /// Checked, or there from the start.
    known: HashMap<PathBuf, Mark>,
    waiting: HashMap<PathBuf, Waiting>,
}

impl Files {
    fn new(quiet: Duration) -> Self {
        Self { quiet, known: HashMap::new(), waiting: HashMap::new() }
    }

    fn know(&mut self, folder: &Path) {
        self.known = list(folder);
    }

    /// The files that are new or different and haven't changed since the last look.
    fn settled(&mut self, folder: &Path, now: Instant) -> Vec<PathBuf> {
        let there = list(folder);
        self.known.retain(|path, _| there.contains_key(path));
        self.waiting.retain(|path, _| there.contains_key(path));
        let mut settled = Vec::new();
        for (path, mark) in there {
            if self.known.get(&path) == Some(&mark) {
                self.waiting.remove(&path);
                continue;
            }
            match self.waiting.get(&path) {
                Some(waiting) if waiting.mark == mark => {
                    if now >= waiting.due {
                        settled.push(path);
                    }
                }
                _ => {
                    self.waiting.insert(path, Waiting { mark, due: now + self.quiet, tries: 0 });
                }
            }
        }
        settled.sort();
        settled
    }

    fn checked(&mut self, path: &Path, done: bool, now: Instant) {
        if done {
            // Known as it was before the check, so a change during the check is noticed.
            if let Some((path, waiting)) = self.waiting.remove_entry(path) {
                self.known.insert(path, waiting.mark);
            }
        } else if let Some(waiting) = self.waiting.get_mut(path) {
            waiting.tries += 1;
            // Something may keep the file open for hours.
            waiting.due = now + self.quiet * 2u32.pow(waiting.tries.min(5));
        }
    }

    fn next(&self) -> Option<Instant> {
        self.waiting.values().map(|waiting| waiting.due).min()
    }
}

/// Every file worth checking, below any depth but never through a link.
fn list(folder: &Path) -> HashMap<PathBuf, Mark> {
    let mut found = HashMap::new();
    let mut folders = vec![folder.to_owned()];
    let mut seen = 0;
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            seen += 1;
            if seen > MOST {
                return found;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file()
                && worth_checking(&path)
                // The directory's own copy of these can lag behind while a file is written.
                && let Ok(file) = fs::metadata(&path)
            {
                found.insert(path, (file.len(), file.modified().ok(), file.created().ok()));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;
    use crate::outcome::is_in_use;
    use crate::testing::Folder;

    const LONG: Duration = Duration::from_secs(20);
    const SHORT: Duration = Duration::from_millis(30);

    /// Reports the name and length of what was checked.
    fn watch(folder: &Path) -> (ImportWatch, Receiver<(String, u64)>) {
        let (send, receive): (Sender<_>, _) = channel();
        let send = Mutex::new(send);
        let check: Check = Box::new(move |path, _| {
            use std::os::windows::fs::OpenOptionsExt;
            match File::options().read(true).share_mode(1).open(path) {
                Err(error) if is_in_use(&error) => return false,
                Err(_) => {}
                Ok(file) => {
                    let _ = send.lock().unwrap().send((crate::paths::file_name(path), file.metadata().unwrap().len()));
                }
            }
            true
        });
        (ImportWatch::with(folder.to_owned(), check, SHORT, SHORT).unwrap(), receive)
    }

    fn quiet(checked: &Receiver<(String, u64)>) {
        assert_eq!(checked.recv_timeout(SHORT * 8), Err(std::sync::mpsc::RecvTimeoutError::Timeout));
    }

    #[test]
    fn new_files_are_checked_once() {
        let folder = Folder::new();
        folder.write("in/old.exe", b"old");
        let (_watch, checked) = watch(&folder.0.join("in"));
        quiet(&checked);
        folder.write("in/new.exe", b"new");
        folder.write("in/readme.txt", b"skipped");
        assert_eq!(checked.recv_timeout(LONG).unwrap(), ("new.exe".into(), 3));
        quiet(&checked);
        folder.write("in/old.exe", b"changed");
        assert_eq!(checked.recv_timeout(LONG).unwrap(), ("old.exe".into(), 7));
        fs::rename(folder.0.join("in/readme.txt"), folder.0.join("in/readme.zip")).unwrap();
        assert_eq!(checked.recv_timeout(LONG).unwrap(), ("readme.zip".into(), 7));
        quiet(&checked);
    }

    #[test]
    fn a_file_is_checked_when_it_is_whole() {
        let folder = Folder::new();
        let (_watch, checked) = watch(&folder.0);
        let mut file = File::create(folder.0.join("a.zip")).unwrap();
        for _ in 0..5 {
            file.write_all(&[0; 1_000]).unwrap();
            std::thread::sleep(SHORT);
        }
        quiet(&checked);
        drop(file);
        assert_eq!(checked.recv_timeout(LONG).unwrap(), ("a.zip".into(), 5_000));
        quiet(&checked);
    }

    #[test]
    fn whole_folders_are_looked_into() {
        let folder = Folder::new();
        folder.write("made/deep/a.exe", b"a");
        folder.write("made/b.lnk", b"bb");
        let imports = folder.0.join("in");
        fs::create_dir(&imports).unwrap();
        let (_watch, checked) = watch(&imports);
        fs::rename(folder.0.join("made"), imports.join("made")).unwrap();
        let mut names = [checked.recv_timeout(LONG).unwrap().0, checked.recv_timeout(LONG).unwrap().0];
        names.sort();
        assert_eq!(names, ["a.exe", "b.lnk"]);
    }

    #[test]
    fn many_files_at_once_are_all_checked() {
        let folder = Folder::new();
        let (_watch, checked) = watch(&folder.0);
        for i in 0..300 {
            folder.write(&format!("{i}.json"), b"{}");
        }
        let names: std::collections::HashSet<_> = (0..300).map(|_| checked.recv_timeout(LONG).unwrap().0).collect();
        assert_eq!(names.len(), 300);
    }

    #[test]
    fn a_removed_folder_is_watched_again_when_it_returns() {
        let folder = Folder::new();
        let imports = folder.0.join("in");
        folder.write("in/a.exe", b"a");
        let (_watch, checked) = watch(&imports);
        fs::remove_dir_all(&imports).unwrap();
        std::thread::sleep(SHORT * 3);
        // The old folder's name is only free once every handle to it is closed.
        while fs::create_dir(&imports).is_err() {
            std::thread::sleep(SHORT);
        }
        folder.write("in/b.exe", b"b");
        assert_eq!(checked.recv_timeout(LONG).unwrap().0, "b.exe");
    }

    #[test]
    fn a_change_during_a_check_is_not_missed() {
        let folder = Folder::new();
        let (path, start) = (folder.write("a.exe", b"one"), Instant::now());
        let mut files = Files::new(QUIET);
        assert!(files.settled(&folder.0, start).is_empty());
        assert_eq!(files.next(), Some(start + QUIET));
        assert!(files.settled(&folder.0, start + QUIET / 2).is_empty());
        assert_eq!(files.settled(&folder.0, start + QUIET), std::slice::from_ref(&path));
        fs::write(&path, b"other").unwrap();
        files.checked(&path, true, start + QUIET);
        assert!(files.settled(&folder.0, start + QUIET).is_empty());
        assert_eq!(files.settled(&folder.0, start + QUIET * 2), std::slice::from_ref(&path));
        // In use: each try waits longer.
        files.checked(&path, false, start);
        assert_eq!(files.next(), Some(start + QUIET * 2));
        for _ in 0..40 {
            files.checked(&path, false, start);
        }
        assert_eq!(files.next(), Some(start + QUIET * 32));
        files.checked(&path, true, start);
        assert_eq!((files.settled(&folder.0, start + LONG).len(), files.next()), (0, None));
    }

    #[test]
    fn stops_at_once() {
        let folder = Folder::new();
        let started = Instant::now();
        drop(watch(&folder.0));
        drop(watch(&folder.0.join("none")));
        assert!(started.elapsed() < LONG);
    }
}

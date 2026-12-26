//! Batch rename for a page: plans the preview in the background while the person types, renames and undoes.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::lock;
use crate::rename::{RenameItem, RenameRule, RenameSource, Renamed, apply, folder_items, plan, undo};

/// The preview follows this long after the last change, so the disk is not asked for every letter typed.
const PAUSE: Duration = Duration::from_millis(200);
const START: &str = "Choose files or a folder to start.";

#[derive(Clone, Debug)]
pub struct RenameSnapshot {
    /// The preview, in the order of the items.
    pub items: Arc<Vec<RenameItem>>,
    /// One line about the preview or what was just done.
    pub summary: String,
    /// The preview matches what was typed, and something would change.
    pub can_rename: bool,
    pub can_undo: bool,
    /// Planning or renaming now.
    pub working: bool,
}

#[derive(Clone, Debug)]
enum Task {
    Files(Vec<PathBuf>),
    Folder(PathBuf),
    Rename,
    Undo,
}

struct State {
    sources: Vec<RenameSource>,
    rule: RenameRule,
    task: Option<Task>,
    /// When to plan again. `None`: the preview matches.
    due: Option<Instant>,
    /// Replaces the usual summary once.
    status: Option<String>,
    items: Arc<Vec<RenameItem>>,
    summary: String,
    done: Vec<Renamed>,
    working: bool,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    changed: Arc<dyn Fn() + Send + Sync>,
}

/// The state behind a batch rename page. Every method returns at once; `changed` runs when [`BatchRename::snapshot`] has
/// something new. Dropping it finishes the rename that is running and forgets the undo.
pub struct BatchRename {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl BatchRename {
    pub fn start(changed: Arc<dyn Fn() + Send + Sync>) -> Self {
        let state = State {
            sources: Vec::new(),
            rule: RenameRule::default(),
            task: None,
            due: None,
            status: None,
            items: Arc::default(),
            summary: START.into(),
            done: Vec::new(),
            working: false,
            stop: false,
        };
        let shared = Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new(), changed });
        let theirs = shared.clone();
        let worker = std::thread::Builder::new().name("Batch rename".into()).spawn(move || run(&theirs)).ok();
        Self { shared, worker }
    }

    /// Renames these files or folders.
    pub fn use_files(&self, files: Vec<PathBuf>) {
        self.give(Task::Files(files));
    }

    /// Renames everything directly in a folder.
    pub fn use_folder(&self, folder: PathBuf) {
        self.give(Task::Folder(folder));
    }

    pub fn set_rule(&self, rule: RenameRule) {
        let mut state = lock(&self.shared.state);
        if state.rule != rule {
            state.rule = rule;
            state.status = None;
            state.due = Some(Instant::now() + PAUSE);
            self.shared.wake.notify_all();
        }
    }

    /// Renames what the preview shows. Does nothing while the preview is behind what was typed.
    pub fn rename(&self) {
        if self.snapshot().can_rename {
            self.give(Task::Rename);
        }
    }

    /// Puts the last batch back. What can't be put back stays for another try.
    pub fn undo(&self) {
        if self.snapshot().can_undo {
            self.give(Task::Undo);
        }
    }

    pub fn snapshot(&self) -> RenameSnapshot {
        let state = lock(&self.shared.state);
        let idle = !state.working && state.task.is_none();
        RenameSnapshot {
            items: state.items.clone(),
            summary: state.summary.clone(),
            can_rename: idle && state.due.is_none() && state.items.iter().any(RenameItem::changes),
            can_undo: idle && !state.done.is_empty(),
            working: !idle || state.due.is_some(),
        }
    }

    fn give(&self, task: Task) {
        lock(&self.shared.state).task = Some(task);
        self.shared.wake.notify_all();
    }
}

impl Drop for BatchRename {
    fn drop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.wake.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(shared: &Shared) {
    loop {
        let mut state = lock(&shared.state);
        let task = loop {
            if state.stop {
                return;
            }
            if state.task.is_some() {
                break state.task.take();
            }
            let now = Instant::now();
            match state.due {
                Some(due) if due <= now => break None,
                Some(due) => state = shared.wake.wait_timeout(state, due - now).unwrap_or_else(PoisonError::into_inner).0,
                None => state = shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
            }
        };
        state.working = true;
        drop(state);
        if catch_unwind(AssertUnwindSafe(|| task.map_or_else(|| preview(shared), |task| perform(shared, task)))).is_err() {
            let mut state = lock(&shared.state);
            state.due = None;
            state.items = Arc::default();
            state.summary = "The preview could not be made.".into();
        }
        lock(&shared.state).working = false;
        let _ = catch_unwind(AssertUnwindSafe(|| (shared.changed)()));
    }
}

fn preview(shared: &Shared) {
    let (sources, rule) = {
        let mut state = lock(&shared.state);
        state.due = None;
        (state.sources.clone(), state.rule.clone())
    };
    let items = plan(&sources, &rule);
    let mut state = lock(&shared.state);
    // A change made meanwhile has set the next preview, and this one would be wrong.
    if state.due.is_none() {
        state.summary = state.status.take().unwrap_or_else(|| summary(&items));
        state.items = Arc::new(items);
    }
}

fn summary(items: &[RenameItem]) -> String {
    if items.is_empty() {
        return START.into();
    }
    let changes = items.iter().filter(|item| item.changes()).count();
    let problems: Vec<String> =
        items.iter().filter_map(|i| i.problem.map(|problem| format!("{} ({problem})", i.old_name))).take(3).collect();
    let skipped = if problems.is_empty() { String::new() } else { format!(" Skipped: {}", problems.join(" ")) };
    format!("{changes} of {} will be renamed.{skipped}", items.len())
}

fn perform(shared: &Shared, task: Task) {
    let (sources, status) = match task {
        Task::Files(files) => (Some(files.into_iter().map(|path| RenameSource { folder: path.is_dir(), path }).collect()), None),
        Task::Folder(folder) => match folder_items(&folder) {
            Ok(items) => (Some(items), None),
            Err(problem) => {
                lock(&shared.state).summary = problem;
                return;
            }
        },
        Task::Rename => {
            let items = lock(&shared.state).items.clone();
            let (done, failures) = apply(&items);
            let mut status = if done.len() == 1 { "1 item renamed.".to_owned() } else { format!("{} items renamed.", done.len()) };
            if !failures.is_empty() {
                status.push_str(&format!(" Not renamed: {}", failures.join("; ")));
            }
            let mut state = lock(&shared.state);
            follow(&mut state.sources, done.iter().map(|item| (&item.from, &item.to)));
            state.done = done;
            (None, Some(status))
        }
        Task::Undo => {
            let done = std::mem::take(&mut lock(&shared.state).done);
            let (remaining, failures) = undo(&done);
            let mut state = lock(&shared.state);
            // Only what really went back changes in the list; the rest keeps its new name and can be tried again.
            follow(&mut state.sources, done.iter().filter(|item| !remaining.contains(item)).map(|item| (&item.to, &item.from)));
            state.done = remaining;
            (None, Some(if failures.is_empty() { "Names put back.".into() } else { format!("Not put back: {}", failures.join("; ")) }))
        }
    };
    let mut state = lock(&shared.state);
    if let Some(sources) = sources {
        state.sources = sources;
    }
    state.status = status;
    state.due = Some(Instant::now());
}

/// Keeps the list pointing at items that were renamed.
fn follow<'a>(sources: &mut [RenameSource], moved: impl Iterator<Item = (&'a PathBuf, &'a PathBuf)>) {
    let moved: std::collections::HashMap<_, _> = moved.collect();
    for source in sources {
        if let Some(next) = moved.get(&source.path) {
            source.path = (*next).clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempFolder;
    use std::sync::mpsc;

    struct Page {
        job: BatchRename,
        news: mpsc::Receiver<()>,
    }

    impl Page {
        fn new() -> Self {
            let (send, news) = mpsc::channel();
            Self { job: BatchRename::start(Arc::new(move || _ = send.send(()))), news }
        }

        /// Waits for the work to be done.
        fn settled(&self) -> RenameSnapshot {
            loop {
                let snapshot = self.job.snapshot();
                if !snapshot.working {
                    return snapshot;
                }
                self.news.recv_timeout(Duration::from_secs(20)).unwrap();
            }
        }
    }

    fn rule(find: &str, replace: &str) -> RenameRule {
        RenameRule { find: find.into(), replace: replace.into(), ..RenameRule::default() }
    }

    #[test]
    fn previews_renames_and_undoes() {
        let folder = TempFolder::new();
        let files: Vec<PathBuf> = ["a 1.txt", "a 2.txt", "b.txt"].map(|name| folder.file(name)).into();
        let page = Page::new();
        let empty = page.settled();
        assert!(empty.summary == START && !empty.can_rename && !empty.can_undo);

        page.job.use_files(files[..2].to_vec());
        assert_eq!(page.settled().summary, "0 of 2 will be renamed.");
        page.job.set_rule(rule("a", "c"));
        page.job.rename(); // too early: the preview is behind
        page.job.set_rule(rule("a 1", "b"));
        let snapshot = page.settled();
        assert_eq!(snapshot.summary, "0 of 2 will be renamed. Skipped: a 1.txt (Another item already has that name.)");
        page.job.set_rule(rule("a", "c"));
        assert!(!page.job.snapshot().can_rename);
        let snapshot = page.settled();
        assert!(snapshot.can_rename && snapshot.summary == "2 of 2 will be renamed.");

        page.job.rename();
        let snapshot = page.settled();
        assert!(snapshot.summary == "2 items renamed." && snapshot.can_undo && !snapshot.can_rename);
        assert_eq!(snapshot.items[0].path, folder.join("c 1.txt"), "the list follows the files");
        page.job.undo();
        let snapshot = page.settled();
        assert!(snapshot.summary == "Names put back." && !snapshot.can_undo && snapshot.can_rename);
        assert!(files.iter().all(|file| file.is_file()));
    }

    #[test]
    fn takes_a_whole_folder_and_says_what_failed() {
        let folder = TempFolder::new();
        folder.file("one.txt");
        std::fs::create_dir(folder.join("Two")).unwrap();
        let page = Page::new();
        page.job.use_folder(folder.path().into());
        page.job.set_rule(rule("o", "0"));
        let snapshot = page.settled();
        assert_eq!(snapshot.items.iter().map(|item| item.new_name.as_str()).collect::<Vec<_>>(), ["0ne.txt", "Tw0"]);
        std::fs::remove_file(folder.join("one.txt")).unwrap();
        page.job.rename();
        let summary = page.settled().summary;
        assert!(summary.starts_with("1 item renamed. Not renamed: one.txt: "), "{summary}");
        page.job.use_folder(folder.join("none"));
        let snapshot = page.settled();
        assert!(!snapshot.summary.is_empty() && !snapshot.summary.contains("os error") && snapshot.items.len() == 2, "{snapshot:?}");
    }
}

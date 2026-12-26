//! A group as it is shown: its items, where the keyboard and the pointer are, and its readings.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::access::Part;
use crate::items::{self, Contents, Icons, Job, Settle, Trouble, Watch};
use crate::layout::{Area, Grid, HEADER, Hit};
use crate::model::DesktopGroup;
use crate::paint::{GroupScene, ICON, Spot, Tile};

/// A folder that can't be read is looked for again, ever less often.
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LAST_RETRY: Duration = Duration::from_secs(300);
/// Letters typed further apart start a new search.
const TYPING: Duration = Duration::from_secs(1);

pub(crate) struct Group {
    pub group: DesktopGroup,
    pub contents: Contents,
    pub tiles: Vec<Tile>,
    /// A number for each item that stays its own while it is shown.
    keys: Vec<i32>,
    next_key: i32,
    icons: Icons,
    /// Whether its items were read at all yet.
    pub read: bool,
    /// Says that the running reading is no longer wanted.
    loading: Option<Arc<AtomicBool>>,
    /// Something changed while it was being read.
    again: bool,
    pub watch: Option<Watch>,
    pub settle: Settle,
    pub retry: Option<Instant>,
    patience: Duration,
    pub scroll: f32,
    pub hover: Option<Hit>,
    pub spot: Option<Spot>,
    pub dropping: bool,
    typed: String,
    typed_at: Option<Instant>,
}

impl Group {
    pub fn new(group: DesktopGroup) -> Self {
        Self {
            group,
            contents: Contents::default(),
            tiles: Vec::new(),
            keys: Vec::new(),
            next_key: 1,
            icons: Icons::new(),
            read: false,
            loading: None,
            again: false,
            watch: None,
            settle: Settle::default(),
            retry: None,
            patience: FIRST_RETRY,
            scroll: 0.0,
            hover: None,
            spot: None,
            dropping: false,
            typed: String::new(),
            typed_at: None,
        }
    }

    pub fn note(&self) -> Option<&'static str> {
        let nothing = self.contents.entries.is_empty();
        match self.contents.trouble {
            Some(_) => self.problem(),
            None if !self.read => None,
            None if self.contents.more => Some("Only the first 200 are shown."),
            None if !nothing => None,
            None if self.group.folder.is_some() => Some("This folder is empty."),
            None if self.group.items.is_empty() => Some("Drop files, folders or shortcuts here."),
            None => Some("Its items can't be found."),
        }
    }

    /// Why it can't show its folder.
    pub fn problem(&self) -> Option<&'static str> {
        self.contents.trouble.map(|trouble| match trouble {
            Trouble::Missing => "This folder can't be found.",
            Trouble::Refused => "Windows doesn't let you open this folder.",
        })
    }

    pub fn grid(&self, width: f32, height: f32) -> Grid {
        let grid = Grid { width, height, count: self.tiles.len(), rolled: self.group.rolled_up, note: self.contents.more, scroll: 0.0 };
        grid.scrolled(self.scroll)
    }

    pub fn height(&self) -> f64 {
        if self.group.rolled_up { f64::from(HEADER) } else { self.group.height }
    }

    pub fn scene(&self, grid: Grid, focused: bool, arranging: bool) -> GroupScene<'_> {
        GroupScene {
            title: &self.group.title,
            grid,
            tiles: &self.tiles,
            note: self.note(),
            hover: self.hover,
            spot: self.spot,
            focused,
            arranging,
            dropping: self.dropping,
        }
    }

    /// Starts reading its items, or notes to do so again when that is under way. The job goes to a thread of its own.
    pub fn read(&mut self, scale: f64) -> Option<(Job, Arc<AtomicBool>)> {
        if self.loading.is_some() {
            self.again = true;
            return None;
        }
        self.retry = None;
        let wanted = Arc::new(AtomicBool::new(true));
        self.loading = Some(wanted.clone());
        let pixels = (f64::from(ICON) * scale).round() as u32;
        self.icons.retain(|_, (_, icon)| icon.size == pixels);
        let job = Job {
            folder: self.group.folder.clone(),
            items: self.group.items.clone(),
            pixels,
            known: self.icons.clone(),
            watch: self.watch.is_none(),
        };
        Some((job, wanted))
    }

    /// Whether what `reading` brings is still wanted.
    pub fn reads(&self, reading: &Arc<AtomicBool>) -> bool {
        self.loading.as_ref().is_some_and(|loading| Arc::ptr_eq(loading, reading))
    }

    /// Leaves a reading that may still be waiting for a slow disk, such as after another folder was chosen.
    pub fn abandon(&mut self) {
        if let Some(wanted) = self.loading.take() {
            wanted.store(false, Ordering::Relaxed);
        }
        self.again = false;
    }

    /// A reading ended. `true` when another one should start.
    pub fn ended(&mut self) -> bool {
        self.loading = None;
        std::mem::take(&mut self.again)
    }

    /// Shows what was read. `false` when it is what was shown already.
    pub fn show(&mut self, contents: Contents, watch: Option<Watch>, now: Instant) -> bool {
        if contents.trouble.is_some() {
            self.watch = None;
            self.retry = Some(now + self.patience);
            self.patience = (self.patience * 2).min(LAST_RETRY);
        } else {
            self.patience = FIRST_RETRY;
            self.watch = watch.or(self.watch.take());
        }
        if self.read && contents == self.contents {
            return false;
        }
        let same = |a: &[items::Entry], b: &[items::Entry]| a.iter().map(|entry| &entry.path).eq(b.iter().map(|entry| &entry.path));
        if !same(&contents.entries, &self.contents.entries) {
            let old: std::collections::HashMap<&str, i32> =
                self.contents.entries.iter().map(|entry| entry.path.as_str()).zip(self.keys.iter().copied()).collect();
            let selected = if let Some(Spot::Item(index)) = self.spot { self.keys.get(index).map(|key| (index, *key)) } else { None };
            let mut next_key = self.next_key;
            let keys: Vec<i32> = contents
                .entries
                .iter()
                .map(|entry| {
                    old.get(entry.path.as_str()).copied().unwrap_or_else(|| {
                        next_key += 1;
                        next_key - 1
                    })
                })
                .collect();
            // The selection stays on its item, or goes to the one that took its place.
            if let Some((index, key)) = selected {
                let at = keys.iter().position(|other| *other == key).or(keys.len().checked_sub(1).map(|last| index.min(last)));
                self.spot = Some(at.map_or(Spot::Header, Spot::Item));
            }
            (self.keys, self.next_key, self.hover) = (keys, next_key, None);
        }
        self.icons.retain(|path, _| contents.entries.iter().any(|entry| entry.path == *path));
        self.contents = contents;
        self.read = true;
        self.dress();
        true
    }

    pub fn add_icons(&mut self, icons: Vec<(String, (u64, Arc<crate::paint::Icon>))>) {
        self.icons.extend(icons);
        self.dress();
    }

    fn dress(&mut self) {
        let tile = |entry: &items::Entry| Tile {
            label: items::label(&entry.path),
            folder: entry.folder,
            icon: self.icons.get(&entry.path).map(|(_, icon)| icon.clone()),
        };
        self.tiles = self.contents.entries.iter().map(tile).collect();
    }

    pub fn path(&self, index: usize) -> Option<&str> {
        self.contents.entries.get(index).map(|entry| entry.path.as_str())
    }

    pub fn selected(&self) -> Option<usize> {
        if let Some(Spot::Item(index)) = self.spot { Some(index).filter(|index| *index < self.tiles.len()) } else { None }
    }

    pub fn index_of(&self, key: i32) -> Option<usize> {
        self.keys.iter().position(|other| *other == key)
    }

    pub fn key(&self, index: usize) -> Option<i32> {
        self.keys.get(index).copied()
    }

    /// Whether letters typed now go on with a search, in which a space is a letter too.
    pub fn typing(&self, now: Instant) -> bool {
        self.typed_at.is_some_and(|at| now.duration_since(at) < TYPING)
    }

    /// The item whose name starts with what is being typed. The same letter again goes to the next one.
    pub fn typed(&mut self, letter: char, now: Instant) -> Option<usize> {
        if !self.typing(now) {
            self.typed.clear();
        }
        self.typed_at = Some(now);
        self.typed.extend(letter.to_lowercase());
        let same = self.typed.chars().all(|other| self.typed.starts_with(other));
        let start = if same { letter.to_lowercase().collect() } else { self.typed.clone() };
        let first = self.selected().map_or(0, |index| if same { index + 1 } else { index });
        let count = self.tiles.len();
        (0..count).map(|step| (first + step) % count).find(|index| self.tiles[*index].label.to_lowercase().starts_with(&start))
    }

    /// Its items for screen readers, `to_screen` giving the place of an area on the screens.
    pub fn parts(&self, grid: &Grid, to_screen: impl Fn(&Area) -> crate::layout::Pixels) -> Vec<Part> {
        let view = grid.view();
        let visible = grid.visible();
        let part = |(index, entry): (usize, &items::Entry)| {
            let cell = grid.cell(index);
            // Only the part in view is on the screen.
            let shown = Area { top: cell.top.clamp(view.top, view.bottom), bottom: cell.bottom.clamp(view.top, view.bottom), ..cell };
            Part {
                key: self.keys.get(index).copied().unwrap_or_default(),
                name: self.tiles.get(index).map(|tile| tile.label.clone()).unwrap_or_default(),
                help: entry.path.clone(),
                rect: to_screen(if visible.contains(&index) { &shown } else { &cell }),
                in_view: visible.contains(&index),
            }
        };
        self.contents.entries.iter().enumerate().map(part).collect()
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.abandon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::Entry;
    use crate::model::tests::group;

    fn contents(names: &[&str]) -> Contents {
        let entry = |name: &&str| Entry { path: format!("C:\\f\\{name}"), folder: false, written: 1 };
        Contents { entries: names.iter().map(entry).collect(), ..Default::default() }
    }

    #[test]
    fn the_selection_stays_on_its_item() {
        let now = Instant::now();
        let mut shown = Group::new(group("a"));
        assert!(shown.note().is_none(), "not read yet");
        assert!(shown.show(contents(&["a", "b", "c"]), None, now) && !shown.show(contents(&["a", "b", "c"]), None, now));
        shown.spot = Some(Spot::Item(1));
        let key = shown.key(1);
        shown.show(contents(&["0", "a", "b", "c"]), None, now);
        assert_eq!((shown.spot, shown.key(2)), (Some(Spot::Item(2)), key));
        assert_ne!(shown.key(0), key);
        shown.show(contents(&["0", "a"]), None, now);
        assert_eq!(shown.spot, Some(Spot::Item(1)), "the one before it, now that it is gone");
        shown.show(contents(&[]), None, now);
        assert_eq!(shown.spot, Some(Spot::Header));
        assert_eq!(shown.note(), Some("Drop files, folders or shortcuts here."));
    }

    #[test]
    fn one_reading_at_a_time() {
        let mut shown = Group::new(group("a"));
        let (_, first) = shown.read(1.0).unwrap();
        assert!(shown.read(1.0).is_none() && shown.read(1.0).is_none());
        assert!(shown.reads(&first));
        assert!(shown.ended(), "changed meanwhile, so once more");
        let (job, second) = shown.read(1.5).unwrap();
        assert_eq!(job.pixels, 48);
        assert!(!shown.ended() && first.load(Ordering::Relaxed));
        shown.read(1.0);
        shown.abandon();
        assert!(!shown.reads(&second) && shown.read(1.0).is_some(), "another folder doesn't wait for a slow one");
        drop(shown);
    }

    #[test]
    fn a_missing_folder_is_looked_for_less_and_less() {
        let now = Instant::now();
        let mut shown = Group::new(DesktopGroup { folder: Some("C:\\f".into()), ..group("a") });
        let missing = || Contents { trouble: Some(Trouble::Missing), ..Default::default() };
        shown.show(missing(), None, now);
        assert_eq!((shown.retry, shown.note()), (Some(now + Duration::from_secs(30)), Some("This folder can't be found.")));
        for _ in 0..6 {
            shown.show(missing(), None, now);
        }
        assert_eq!(shown.retry, Some(now + Duration::from_secs(300)));
        shown.read(1.0);
        shown.show(contents(&[]), None, now);
        assert_eq!((shown.retry, shown.note(), shown.problem()), (None, Some("This folder is empty."), None));
    }

    #[test]
    fn typing_finds_items() {
        let now = Instant::now();
        let mut shown = Group::new(group("a"));
        shown.show(contents(&["Alpha", "Beta", "bravo", "Über uns"]), None, now);
        assert_eq!(shown.typed('b', now), Some(1));
        shown.spot = Some(Spot::Item(1));
        assert_eq!(shown.typed('b', now), Some(2), "the same letter goes on to the next");
        shown.spot = Some(Spot::Item(2));
        let later = now + Duration::from_secs(2);
        assert!(!shown.typing(later));
        assert_eq!(shown.typed('b', later), Some(1), "around the end");
        shown.spot = Some(Spot::Item(1));
        assert_eq!(shown.typed('r', later), Some(2));
        assert_eq!(shown.typed('x', later), None);
        assert_eq!(shown.typed('ü', later + Duration::from_secs(2)), Some(3));
        assert_eq!(Group::new(group("b")).typed('a', now), None);
    }
}

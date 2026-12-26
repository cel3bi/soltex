//! The bookkeeping: which elements exist, which of them the look and the rules are for, and what was changed on them.
//! No XAML here, so all of it can be tested: `C` stands for a change made to an element, with the value it had before.
//!
//! What a method gives back belongs to XAML and may only be dropped once the book is no longer locked.
//!
//! A change keeps its element alive, so no other element can get the same handle meanwhile. When the element leaves the
//! tree, it is kept for a moment in case it comes back (`left`), and is then to be undone.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use crate::abi::Handle;
use crate::settings::{Counts, Rules};

/// More elements than any taskbar has; past this, new ones are not followed.
const MOST_ELEMENTS: usize = 32_768;
const MOST_TARGETS: usize = 32;
const MOST_STYLED: usize = 1024;
/// Changed elements that left the tree a moment ago.
const MOST_LEFT: usize = 512;
const MOST_PENDING: usize = 256;
/// Longer than any branch.
const MOST_DEPTH: usize = 256;
/// How far below `Taskbar.TaskbarBackground` its rectangles may be.
const TARGET_DEPTH: usize = 4;
/// How many ancestors are tried for a size.
const MOST_SIZE_CANDIDATES: usize = 8;

const FRAME: u8 = 1; // Taskbar.TaskbarFrame, which has the size of its taskbar
const ISLAND: u8 = 2; // the root of a XAML island, which knows its window
const BACKGROUND: u8 = 4; // Taskbar.TaskbarBackground
const STYLED: u8 = 8; // has an entry in `styled`

/// ASCII text in UTF-16, at compile time.
const fn utf16<const N: usize>(text: &str) -> [u16; N] {
    let bytes = text.as_bytes();
    assert!(bytes.len() == N);
    let mut units = [0; N];
    let mut i = 0;
    while i < N {
        units[i] = bytes[i] as u16;
        i += 1;
    }
    units
}

macro_rules! names {
    ($($name:ident = $text:literal;)*) => { $(const $name: &[u16] = &utf16::<{ $text.len() }>($text);)* };
}

names! {
    TASKBAR_FRAME = "Taskbar.TaskbarFrame";
    TASKBAR_BACKGROUND = "Taskbar.TaskbarBackground";
    ISLAND_ROOT = "Windows.UI.Xaml.Hosting.DesktopWindowXamlSource";
    RECTANGLE = "Windows.UI.Xaml.Shapes.Rectangle";
    // The names, which a test host can give to elements of its own.
    FRAME_NAME = "TaskbarFrame";
    BACKGROUND_NAME = "TaskbarBackground";
    FILL_NAME = "BackgroundFill";
    STROKE_NAME = "BackgroundStroke";
}

struct Element {
    parent: Handle,
    /// The anchor types it is of, one bit each.
    anchors: u16,
    flags: u8,
    /// The walk of the tree that last reported it.
    walk: u8,
}

/// Handles are addresses: spreading their bits is enough.
#[derive(Default)]
struct HandleHasher(u64);

impl Hasher for HandleHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(u64::from(*byte));
        }
    }
    fn write_u64(&mut self, value: u64) {
        let mixed = (self.0 ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 32);
    }
}

/// An element that joined the tree.
pub struct Added<'a> {
    pub handle: Handle,
    /// 0 for a root.
    pub parent: Handle,
    pub type_name: &'a [u16],
    pub name: &'a [u16],
    /// The thread it belongs to.
    pub thread: u32,
}

/// The taskbar window a rectangle is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub window: isize,
    /// `None` when its island named the window: that holds as long as the window. Otherwise it was matched by size
    /// under this [`crate::settings::TaskbarLooks::key`], which a later resize does not undo.
    pub by_size: Option<u64>,
}

/// A background rectangle, the fill or the line of a taskbar.
struct Target<C> {
    handle: Handle,
    thread: u32,
    stroke: bool,
    change: Option<C>,
    /// The change is with the pass that is working on it.
    taken: bool,
    result: i32,
    place: Option<Place>,
    /// The last pass showed its own taskbar's look.
    mapped: bool,
}

/// An element with a rule for it.
struct Styled<C> {
    handle: Handle,
    thread: u32,
    rule: usize,
    change: Option<C>,
    /// Of the one try. A rule that failed on an element is not tried on it again.
    result: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Target { stroke: bool },
    Rule(usize),
}

/// A changed element that left the tree.
struct Left<C> {
    handle: Handle,
    thread: u32,
    used: Use,
    change: C,
}

/// An element reported before its parents: XAML puts a removed branch back from the inside out.
#[derive(Clone, Copy)]
struct Pending {
    handle: Handle,
    thread: u32,
    /// `Some(stroke)` for a background rectangle.
    rectangle: Option<bool>,
    /// The rules that fit it, one bit each, if it turns out to be in the right place.
    rules: u64,
    /// The first unknown element above it.
    missing: Handle,
}

/// What is above an element.
struct Above {
    anchors: u16,
    /// How far up the nearest `Taskbar.TaskbarBackground` is.
    background: Option<usize>,
    /// The first unknown element, if the branch is not complete.
    missing: Option<Handle>,
}

pub struct Book<C> {
    elements: HashMap<Handle, Element, BuildHasherDefault<HandleHasher>>,
    /// Elements were removed since orphans were last looked for.
    removed: bool,
    walk: u8,
    rules: Arc<Rules>,
    /// Counts changes of the rules.
    generation: u32,
    targets: Vec<Target<C>>,
    styled: Vec<Styled<C>>,
    left: Vec<Left<C>>,
    pending: Vec<Pending>,
    /// Changes of rules that are gone, on threads that did not answer in time.
    owed: Vec<(u32, C)>,
    /// Why the tree could not be walked for the rules.
    walk_result: i32,
}

/// A rectangle for a pass to work on.
#[derive(Debug, PartialEq)]
pub struct TargetWork {
    pub handle: Handle,
    pub stroke: bool,
    pub place: Option<Place>,
    /// The root of its island, as far as known.
    pub island: Handle,
    /// Elements whose size may be the taskbar's, best first.
    pub sizes: Vec<Handle>,
}

/// A rule for a pass to apply to an element.
#[derive(Debug, PartialEq)]
pub struct StyleWork {
    pub handle: Handle,
    pub rule: usize,
}

impl<C> Book<C> {
    pub fn new() -> Self {
        Self {
            elements: HashMap::default(),
            removed: false,
            walk: 0,
            rules: Arc::default(),
            generation: 0,
            targets: Vec::new(),
            styled: Vec::new(),
            left: Vec::new(),
            pending: Vec::new(),
            owed: Vec::new(),
            walk_result: 0,
        }
    }

    // ---- the tree ----

    /// Notes an element. True when there is something new to do on its thread.
    pub fn add(&mut self, new: &Added) -> bool {
        let rules = self.rules.clone();
        let mut flags = self.elements.get(&new.handle).map_or(0, |known| known.flags & STYLED);
        if new.type_name == TASKBAR_FRAME || new.name == FRAME_NAME {
            flags |= FRAME;
        }
        if new.type_name == ISLAND_ROOT {
            flags |= ISLAND;
        }
        if new.type_name == TASKBAR_BACKGROUND || new.name == BACKGROUND_NAME {
            flags |= BACKGROUND;
        }
        let anchors = bits(rules.anchors.iter().map(|anchor| **anchor == *new.type_name)) as u16;
        self.put(new.handle, Element { parent: new.parent, anchors, flags, walk: self.walk });

        let rectangle = (new.name == FILL_NAME || new.name == STROKE_NAME) && new.type_name == RECTANGLE;
        let fits = |wanted: &[u16], text: &[u16]| wanted.is_empty() || wanted == text;
        let matching = bits(rules.list.iter().map(|rule| fits(&rule.name, new.name) && fits(&rule.type_name, new.type_name)));
        let mut work = false;
        if rectangle || matching != 0 {
            let stroke = rectangle.then_some(new.name == STROKE_NAME);
            work |= self.sort_in(Pending { handle: new.handle, thread: new.thread, rectangle: stroke, rules: matching, missing: 0 });
        }
        // Branches this element was missing from. Taken out first: one still incomplete is put back.
        if self.pending.iter().any(|pending| pending.missing == new.handle) {
            let (found, others): (Vec<_>, _) =
                std::mem::take(&mut self.pending).into_iter().partition(|pending| pending.missing == new.handle);
            self.pending = others;
            for pending in found {
                work |= self.sort_in(pending);
            }
        }
        work
    }

    /// Forgets an element that left the tree on `thread`. Usually every element of a removed branch is reported; in case
    /// only the top one is, the rectangles anywhere below it go too.
    pub fn remove(&mut self, handle: Handle, thread: u32) -> Vec<C> {
        let mut unused = Vec::new();
        for index in (0..self.targets.len()).rev() {
            if self.targets[index].thread == thread && self.is_within(self.targets[index].handle, handle) {
                self.drop_target(index, &mut unused);
            }
        }
        self.pending.retain(|pending| pending.handle != handle);
        if let Some(element) = self.elements.remove(&handle) {
            self.removed = true;
            if element.flags & STYLED != 0 {
                for index in (0..self.styled.len()).rev() {
                    if self.styled[index].handle == handle {
                        self.drop_styled(index, &mut unused);
                    }
                }
            }
        }
        unused
    }

    fn put(&mut self, handle: Handle, element: Element) {
        if let Some(known) = self.elements.get_mut(&handle) {
            *known = element;
            return;
        }
        if self.elements.len() >= MOST_ELEMENTS {
            self.forget_orphans();
        }
        if self.elements.len() < MOST_ELEMENTS && self.elements.try_reserve(1).is_ok() {
            self.elements.insert(handle, element);
        }
    }

    /// If only the top of a removed branch is reported, the elements below it stay behind without their parent.
    fn forget_orphans(&mut self) {
        while std::mem::take(&mut self.removed) {
            let orphans: Vec<Handle> = self
                .elements
                .iter()
                .filter(|(_, element)| element.parent != 0 && !self.elements.contains_key(&element.parent))
                .map(|(handle, _)| *handle)
                .collect();
            for orphan in orphans {
                self.elements.remove(&orphan);
                self.removed = true; // its children are orphans now
            }
        }
    }

    fn look_up(&self, handle: Handle) -> Above {
        let mut above = Above { anchors: 0, background: None, missing: None };
        let mut at = handle;
        for depth in 0..MOST_DEPTH {
            let Some(element) = self.elements.get(&at) else {
                above.missing = Some(at);
                break;
            };
            above.anchors |= element.anchors;
            if depth > 0 && element.flags & BACKGROUND != 0 && above.background.is_none() {
                above.background = Some(depth);
            }
            if element.parent == 0 {
                break;
            }
            at = element.parent;
        }
        above
    }

    fn is_within(&self, handle: Handle, branch: Handle) -> bool {
        let mut at = handle;
        for _ in 0..MOST_DEPTH {
            if at == branch {
                return true;
            }
            match self.elements.get(&at) {
                Some(element) if element.parent != 0 => at = element.parent,
                _ => return false,
            }
        }
        false
    }

    /// Gives an element its look and its rules, as far as its place in the tree is known, and keeps the rest pending.
    fn sort_in(&mut self, mut pending: Pending) -> bool {
        let above = self.look_up(pending.handle);
        let mut work = false;
        if let (Some(stroke), Some(depth)) = (pending.rectangle, above.background) {
            pending.rectangle = None;
            work |= depth <= TARGET_DEPTH && self.add_target(pending.handle, pending.thread, stroke);
        }
        let rules = self.rules.clone();
        for (index, rule) in rules.list.iter().enumerate() {
            let bit = 1 << index;
            if pending.rules & bit != 0 && rule.anchor.is_none_or(|anchor| above.anchors & (1 << anchor) != 0) {
                pending.rules &= !bit;
                work |= self.add_styled(pending.handle, pending.thread, index);
            }
        }
        if let Some(missing) = above.missing
            && (pending.rectangle.is_some() || pending.rules != 0)
        {
            if self.pending.len() == MOST_PENDING {
                self.pending.remove(0);
            }
            self.pending.push(Pending { missing, ..pending });
        }
        work
    }

    /// Before the tree is reported from the start again.
    pub fn start_walk(&mut self) {
        self.walk = self.walk.wrapping_add(1);
    }

    /// After that: elements not reported this time left while nobody was listening.
    pub fn finish_walk(&mut self, result: i32) -> Vec<C> {
        self.walk_result = result;
        let mut unused = Vec::new();
        if result < 0 || self.elements.len() >= MOST_ELEMENTS {
            return unused;
        }
        let walk = self.walk;
        self.elements.retain(|_, element| element.walk == walk);
        self.pending.retain(|pending| self.elements.contains_key(&pending.handle));
        for index in (0..self.targets.len()).rev() {
            if !self.elements.contains_key(&self.targets[index].handle) {
                self.drop_target(index, &mut unused);
            }
        }
        for index in (0..self.styled.len()).rev() {
            if !self.elements.contains_key(&self.styled[index].handle) {
                self.drop_styled(index, &mut unused);
            }
        }
        unused
    }

    // ---- changed elements that left the tree ----

    fn leave(&mut self, left: Left<C>, unused: &mut Vec<C>) {
        if self.left.len() == MOST_LEFT {
            unused.push(self.left.remove(0).change);
        }
        self.left.push(left);
    }

    fn come_back(&mut self, handle: Handle, thread: u32, used: Use) -> Option<C> {
        let index = self.left.iter().position(|left| left.handle == handle && left.thread == thread && left.used == used)?;
        Some(self.left.remove(index).change)
    }

    pub fn has_left(&self, thread: u32) -> bool {
        self.left.iter().any(|left| left.thread == thread)
    }

    /// The changes of the thread's elements that did not come back.
    pub fn take_left(&mut self, thread: u32) -> Vec<C> {
        self.left.extract_if(.., |left| left.thread == thread).map(|left| left.change).collect()
    }

    // ---- the look ----

    fn add_target(&mut self, handle: Handle, thread: u32, stroke: bool) -> bool {
        if self.targets.len() == MOST_TARGETS || self.targets.iter().any(|target| target.handle == handle) {
            return false;
        }
        let change = self.come_back(handle, thread, Use::Target { stroke });
        self.targets.push(Target { handle, thread, stroke, change, taken: false, result: 0, place: None, mapped: false });
        true
    }

    fn drop_target(&mut self, index: usize, unused: &mut Vec<C>) {
        let target = self.targets.swap_remove(index);
        if let Some(change) = target.change {
            let used = Use::Target { stroke: target.stroke };
            self.leave(Left { handle: target.handle, thread: target.thread, used, change }, unused);
        }
    }

    /// The thread's rectangles; `places` when the taskbars differ and it matters which one each is in.
    pub fn target_work(&self, thread: u32, places: bool) -> Vec<TargetWork> {
        self.targets
            .iter()
            .filter(|target| target.thread == thread)
            .map(|target| {
                let (island, sizes) = if places { self.whereabouts(target.handle) } else { (0, Vec::new()) };
                TargetWork { handle: target.handle, stroke: target.stroke, place: target.place, island, sizes }
            })
            .collect()
    }

    /// The nearest island root above, or else the topmost element known, which may turn out to be one; and the elements
    /// to size the taskbar by: the nearest frame, or else those above from the top down.
    fn whereabouts(&self, handle: Handle) -> (Handle, Vec<Handle>) {
        let mut chain = Vec::new();
        let (mut at, mut frame, mut island) = (handle, None, None);
        while let Some(element) = self.elements.get(&at) {
            if chain.len() == MOST_DEPTH {
                break;
            }
            chain.push(at);
            if element.flags & FRAME != 0 {
                frame = frame.or(Some(at));
            }
            if element.flags & ISLAND != 0 {
                island = Some(at);
                break;
            }
            at = element.parent;
        }
        let top = chain.last().copied().unwrap_or(0);
        let sizes = frame.map_or_else(|| chain.iter().rev().take(MOST_SIZE_CANDIDATES).copied().collect(), |frame| vec![frame]);
        (island.unwrap_or(top), sizes)
    }

    /// Hands a rectangle's change to the pass. `None` when the rectangle is gone.
    pub fn take_target(&mut self, handle: Handle, thread: u32) -> Option<Option<C>> {
        let target = self.targets.iter_mut().find(|target| target.handle == handle && target.thread == thread && !target.taken)?;
        target.taken = true;
        Some(target.change.take())
    }

    /// The result of a pass on a rectangle. If it left the tree meanwhile, its change is kept as for any other.
    pub fn finish_target(&mut self, thread: u32, work: &TargetWork, change: Option<C>, mapped: bool, result: i32) -> Vec<C> {
        let mut unused = Vec::new();
        if let Some(target) = self.targets.iter_mut().find(|target| target.handle == work.handle) {
            (target.taken, target.place, target.mapped, target.result) = (false, work.place, mapped, result);
            unused.extend(std::mem::replace(&mut target.change, change));
        } else if let Some(change) = change {
            self.leave(Left { handle: work.handle, thread, used: Use::Target { stroke: work.stroke }, change }, &mut unused);
        }
        unused
    }

    // ---- the rules ----

    pub fn rules(&self) -> (Arc<Rules>, u32) {
        (self.rules.clone(), self.generation)
    }

    /// Takes the rules away: from here on no new element matches, and every thread has to call [`Self::take_styles`].
    pub fn clear_rules(&mut self) {
        self.rules = Arc::default();
        self.generation = self.generation.wrapping_add(1);
        for pending in &mut self.pending {
            pending.rules = 0;
        }
        self.pending.retain(|pending| pending.rectangle.is_some());
    }

    /// The new rules, before the tree is walked for them. What a thread has not handed over by now, it still owes.
    /// Returns how many that are.
    pub fn set_rules(&mut self, rules: Rules) -> usize {
        self.owed.extend(self.styled.drain(..).filter_map(|styled| Some((styled.thread, styled.change?))));
        let left = self.left.extract_if(.., |left| matches!(left.used, Use::Rule(_)));
        self.owed.extend(left.map(|left| (left.thread, left.change)));
        self.rules = Arc::new(rules);
        self.owed.len()
    }

    /// Every change made for a rule on this thread, to be undone, and no element of it is styled any more.
    pub fn take_styles(&mut self, thread: u32) -> Vec<C> {
        let mut changes = self.take_owed(thread);
        changes.extend(self.styled.extract_if(.., |styled| styled.thread == thread).filter_map(|styled| styled.change));
        let left = self.left.extract_if(.., |left| left.thread == thread && matches!(left.used, Use::Rule(_)));
        changes.extend(left.map(|left| left.change));
        changes
    }

    /// Changes of earlier rules this thread did not get to undo.
    pub fn take_owed(&mut self, thread: u32) -> Vec<C> {
        self.owed.extract_if(.., |(owner, _)| *owner == thread).map(|(_, change)| change).collect()
    }

    fn add_styled(&mut self, handle: Handle, thread: u32, rule: usize) -> bool {
        if self.styled.len() == MOST_STYLED || self.styled.iter().any(|styled| styled.handle == handle && styled.rule == rule) {
            return false;
        }
        let Some(element) = self.elements.get_mut(&handle) else { return false };
        element.flags |= STYLED;
        let change = self.come_back(handle, thread, Use::Rule(rule));
        self.styled.push(Styled { handle, thread, rule, change, result: 0 });
        true
    }

    fn drop_styled(&mut self, index: usize, unused: &mut Vec<C>) {
        let styled = self.styled.swap_remove(index);
        if let Some(change) = styled.change {
            let used = Use::Rule(styled.rule);
            self.leave(Left { handle: styled.handle, thread: styled.thread, used, change }, unused);
        }
    }

    /// The rules to apply on this thread.
    pub fn style_work(&self, thread: u32) -> Vec<StyleWork> {
        self.styled
            .iter()
            .filter(|styled| styled.thread == thread && styled.change.is_none() && styled.result >= 0)
            .map(|styled| StyleWork { handle: styled.handle, rule: styled.rule })
            .collect()
    }

    /// The result of applying a rule. A change that is not wanted any more, because the rules were replaced or the element
    /// left the tree meanwhile, comes back to be undone.
    pub fn finish_style(&mut self, work: &StyleWork, generation: u32, change: Result<C, i32>) -> Option<C> {
        let current = generation == self.generation;
        let styled = self.styled.iter_mut().find(|styled| current && styled.handle == work.handle && styled.rule == work.rule);
        match (styled, change) {
            (Some(styled), Ok(change)) if styled.change.is_none() => {
                styled.change = Some(change);
                None
            }
            (Some(styled), Err(result)) => {
                styled.result = result;
                None
            }
            (_, change) => change.ok(),
        }
    }

    // ----

    /// A XAML thread ended.
    pub fn forget_thread(&mut self, thread: u32) -> Vec<C> {
        let mut unused = self.take_styles(thread);
        unused.extend(self.targets.extract_if(.., |target| target.thread == thread).filter_map(|target| target.change));
        unused.extend(self.take_left(thread));
        self.pending.retain(|pending| pending.thread != thread);
        unused
    }

    pub fn counts(&self) -> Counts {
        let first = |mut results: Box<dyn Iterator<Item = i32> + '_>| results.find(|result| *result < 0).unwrap_or(0);
        let mut windows: Vec<isize> =
            self.targets.iter().filter(|target| target.mapped).filter_map(|target| target.place).map(|place| place.window).collect();
        windows.sort_unstable();
        windows.dedup();
        let walk = if self.rules.list.is_empty() { 0 } else { self.walk_result };
        Counts {
            targets: self.targets.len(),
            applied: self.targets.iter().filter(|target| target.result >= 0).count(),
            mapped: self.targets.iter().filter(|target| target.mapped).count(),
            windows: windows.len(),
            result: first(Box::new(self.targets.iter().map(|target| target.result))),
            styled: self.styled.len(),
            style_applied: self.styled.iter().filter(|styled| styled.change.is_some()).count(),
            style_result: first(Box::new(self.styled.iter().map(|styled| styled.result).chain([walk]))),
        }
    }
}

/// One bit for each true, the first in bit 0.
fn bits(flags: impl Iterator<Item = bool>) -> u64 {
    flags.enumerate().filter(|(_, set)| *set).fold(0, |bits, (index, _)| bits | 1 << index)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UI: u32 = 7;
    const OTHER: u32 = 8;
    const BORDER: &str = "Windows.UI.Xaml.Controls.Border";
    const RECT: &str = "Windows.UI.Xaml.Shapes.Rectangle";
    const BUTTON: &str = "Taskbar.TaskListButton";

    fn add(book: &mut Book<&'static str>, handle: Handle, parent: Handle, type_name: &str, name: &str) -> bool {
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        book.add(&Added { handle, parent, type_name: &units(type_name), name: &units(name), thread: UI })
    }

    fn with_rules(lines: &[&str]) -> Book<&'static str> {
        let mut book = Book::new();
        book.set_rules(Rules::parse(&lines.iter().map(|line| (*line).to_owned()).collect::<Vec<_>>()));
        book
    }

    /// Island 1, frame 2, background 3, grid 4, fill 5, stroke 6.
    fn taskbar(book: &mut Book<&'static str>) {
        assert!(!add(book, 1, 0, "Windows.UI.Xaml.Hosting.DesktopWindowXamlSource", ""));
        assert!(!add(book, 2, 1, "Taskbar.TaskbarFrame", ""));
        assert!(!add(book, 3, 2, "Taskbar.TaskbarBackground", ""));
        assert!(!add(book, 4, 3, "Windows.UI.Xaml.Controls.Grid", ""));
        assert!(add(book, 5, 4, RECT, "BackgroundFill"));
        assert!(add(book, 6, 4, RECT, "BackgroundStroke"));
    }

    fn change(book: &mut Book<&'static str>, handle: Handle, change: &'static str) {
        let work = book.target_work(UI, false).into_iter().find(|work| work.handle == handle).unwrap();
        assert_eq!(book.take_target(handle, UI), Some(None));
        assert!(book.finish_target(UI, &work, Some(change), false, 0).is_empty());
    }

    #[test]
    fn finds_the_background_and_where_it_is() {
        let mut book = Book::new();
        taskbar(&mut book);
        let work = book.target_work(UI, true);
        assert_eq!(work.iter().map(|w| (w.handle, w.stroke)).collect::<Vec<_>>(), [(5, false), (6, true)]);
        assert_eq!((work[0].island, &work[0].sizes[..]), (1, &[2][..]));
        assert!(book.target_work(OTHER, true).is_empty());
        // Reported again, not under a background, of another type, or too deep.
        assert!(!add(&mut book, 5, 4, RECT, "BackgroundFill"));
        assert!(!add(&mut book, 7, 2, RECT, "BackgroundFill"));
        assert!(!add(&mut book, 8, 4, BORDER, "BackgroundFill"));
        for (handle, parent) in [(10, 4), (11, 10), (12, 11)] {
            add(&mut book, handle, parent, BORDER, "");
        }
        assert!(add(&mut book, 13, 11, RECT, "BackgroundFill"), "4 below");
        assert!(!add(&mut book, 14, 12, RECT, "BackgroundFill"), "5 below");
        assert_eq!(book.counts().targets, 3);

        // Without a frame, sizes are tried from the top down.
        let mut book = Book::new();
        for (handle, parent, name) in [(1, 0, ""), (2, 1, "TaskbarBackground")] {
            add(&mut book, handle, parent, BORDER, name);
        }
        add(&mut book, 3, 2, RECT, "BackgroundFill");
        let work = book.target_work(UI, true);
        assert_eq!((work[0].island, &work[0].sizes[..]), (1, &[1, 2, 3][..]));
    }

    #[test]
    fn a_branch_put_back_from_the_inside_out_keeps_its_change() {
        let mut book = Book::new();
        taskbar(&mut book);
        change(&mut book, 5, "windows' own");
        for handle in [5, 6, 4, 3] {
            assert!(book.remove(handle, UI).is_empty());
        }
        assert_eq!((book.counts().targets, book.left.len()), (0, 1));
        assert!(!add(&mut book, 5, 4, RECT, "BackgroundFill"));
        assert!(!add(&mut book, 6, 4, RECT, "BackgroundStroke"));
        assert!(!add(&mut book, 4, 3, "Windows.UI.Xaml.Controls.Grid", ""));
        assert!(add(&mut book, 3, 2, "Taskbar.TaskbarBackground", ""));
        assert_eq!((book.counts().targets, book.left.len(), book.pending.len()), (2, 0, 0));
        assert_eq!(book.take_target(5, UI), Some(Some("windows' own")));
        assert_eq!(book.take_target(6, UI), Some(None));
        // Not twice at a time.
        assert_eq!(book.take_target(5, UI), None);
    }

    #[test]
    fn only_the_top_of_a_branch_is_reported() {
        let mut book = Book::new();
        taskbar(&mut book);
        change(&mut book, 5, "kept");
        assert!(book.remove(3, OTHER).is_empty());
        assert_eq!(book.counts().targets, 2, "another thread's removal is about other elements");
        taskbar_background(&mut book);
        book.remove(3, UI);
        assert_eq!((book.counts().targets, book.left.len()), (0, 1));
        book.forget_orphans();
        assert_eq!(book.elements.len(), 2);

        fn taskbar_background(book: &mut Book<&'static str>) {
            add(book, 3, 2, "Taskbar.TaskbarBackground", "");
        }
    }

    #[test]
    fn a_rectangle_that_leaves_during_a_pass_is_undone() {
        let mut book = Book::new();
        taskbar(&mut book);
        let work = book.target_work(UI, false).remove(0);
        book.take_target(5, UI).unwrap();
        book.remove(5, UI);
        assert!(book.finish_target(UI, &work, Some("changed"), false, 0).is_empty());
        assert!(book.has_left(UI) && !book.has_left(OTHER) && book.take_left(OTHER).is_empty());
        assert_eq!(book.take_left(UI), ["changed"]);
    }

    #[test]
    fn rules_match_type_name_and_place() {
        let mut book = with_rules(&[
            "Taskbar.TaskListButton|Windows.UI.Xaml.Controls.Border|Part|A.B|1",
            "||Part|A.B|2",
            "|Taskbar.TaskListButton||A.B|3",
            "Taskbar.TaskListButton|Taskbar.TaskListButton||A.B|4",
        ]);
        assert!(add(&mut book, 1, 0, BUTTON, ""));
        assert!(add(&mut book, 2, 1, BORDER, "Part"));
        assert!(!add(&mut book, 3, 1, BORDER, ""));
        assert!(add(&mut book, 4, 0, BORDER, "Part"));
        let work = |book: &Book<_>| book.style_work(UI).iter().map(|w| (w.handle, w.rule)).collect::<Vec<_>>();
        assert_eq!(work(&book), [(1, 2), (1, 3), (2, 0), (2, 1), (4, 1)]);
        let generation = book.rules().1;
        for (index, item) in book.style_work(UI).iter().enumerate() {
            assert_eq!(book.finish_style(item, generation, if index == 1 { Err(-5) } else { Ok("own") }), None);
        }
        assert!(work(&book).is_empty(), "a failed one is not tried again");
        let counts = book.counts();
        assert_eq!((counts.styled, counts.style_applied, counts.style_result), (5, 4, -5));
    }

    #[test]
    fn a_styled_element_that_comes_back_keeps_its_change() {
        let mut book = with_rules(&["Taskbar.TaskListButton||Part|A.B|1"]);
        let generation = book.rules().1;
        add(&mut book, 1, 0, BUTTON, "");
        add(&mut book, 2, 1, BORDER, "Part");
        let item = book.style_work(UI).remove(0);
        book.finish_style(&item, generation, Ok("own"));
        book.remove(2, UI);
        book.remove(1, UI);
        assert_eq!(book.counts().styled, 0);
        assert!(!add(&mut book, 2, 1, BORDER, "Part"));
        assert!(add(&mut book, 1, 0, BUTTON, ""), "known to be inside a button only now");
        assert!(book.style_work(UI).is_empty() && !book.has_left(UI));
        assert_eq!(book.counts().style_applied, 1);

        // After it was undone, it is styled afresh.
        book.remove(2, UI);
        assert_eq!(book.take_left(UI), ["own"]);
        add(&mut book, 2, 1, BORDER, "Part");
        assert_eq!(book.style_work(UI), [StyleWork { handle: 2, rule: 0 }]);
    }

    #[test]
    fn replacing_the_rules_undoes_every_change_once() {
        let mut book = with_rules(&["||Part|A.B|1"]);
        let generation = book.rules().1;
        for handle in 1..=4 {
            add(&mut book, handle, 0, BORDER, "Part");
        }
        let work = book.style_work(UI);
        for item in &work[..3] {
            book.finish_style(item, generation, Ok("own"));
        }
        book.remove(3, UI);
        book.clear_rules();
        assert!(!add(&mut book, 9, 0, BORDER, "Part"), "no rule in between");
        // The fourth was being applied while the rules went away.
        assert_eq!(book.finish_style(&work[3], generation, Ok("late")), Some("late"));
        assert_eq!(book.take_styles(UI), ["own"; 3]);
        assert_eq!(book.set_rules(Rules::default()), 0);
        assert_eq!(book.counts(), Counts::default());

        // A thread that did not answer undoes them later.
        let mut book = with_rules(&["||Part|A.B|1"]);
        add(&mut book, 1, 0, BORDER, "Part");
        book.finish_style(&book.style_work(UI).remove(0), book.rules().1, Ok("own"));
        book.clear_rules();
        assert_eq!(book.set_rules(Rules::parse(&["||Part|A.B|2".to_owned()])), 1);
        assert!(book.take_owed(OTHER).is_empty());
        assert_eq!(book.take_owed(UI), ["own"]);
    }

    #[test]
    fn a_new_walk_finds_what_left_unnoticed() {
        let mut book = with_rules(&["||BackgroundFill|A.B|1"]);
        taskbar(&mut book);
        change(&mut book, 5, "fill");
        change(&mut book, 6, "stroke");
        book.start_walk();
        for (handle, parent, type_name, name) in [
            (1, 0, "Windows.UI.Xaml.Hosting.DesktopWindowXamlSource", ""),
            (2, 1, "Taskbar.TaskbarFrame", ""),
            (3, 2, "Taskbar.TaskbarBackground", ""),
            (4, 3, BORDER, ""),
        ] {
            add(&mut book, handle, parent, type_name, name);
        }
        add(&mut book, 5, 4, RECT, "BackgroundFill");
        assert!(book.finish_walk(0).is_empty());
        let counts = book.counts();
        assert_eq!((counts.targets, counts.styled, book.left.len(), book.elements.len()), (1, 1, 1, 5));
        // A walk that failed says nothing about the elements, and the report says so.
        book.start_walk();
        book.finish_walk(-1);
        assert_eq!((book.counts().targets, book.counts().style_result), (1, -1));
    }

    #[test]
    fn everything_is_bounded() {
        let mut book = with_rules(&["Nowhere||Part|A.B|1", "||All|A.B|1"]);
        for handle in 1..40_000 {
            add(&mut book, handle, handle + 1_000_000, BORDER, if handle % 2 == 0 { "Part" } else { "All" });
        }
        assert_eq!((book.elements.len(), book.pending.len(), book.styled.len()), (MOST_ELEMENTS, MOST_PENDING, MOST_STYLED));
        // A loop in the tree, which cannot be, ends too.
        let mut book = Book::new();
        add(&mut book, 1, 2, BORDER, "");
        add(&mut book, 2, 1, BORDER, "");
        assert!(!add(&mut book, 3, 2, RECT, "BackgroundFill"));
        assert!(!book.is_within(3, 9));

        let mut book = Book::new();
        taskbar(&mut book);
        let work = book.target_work(UI, false).remove(0);
        let mut unused = Vec::new();
        for handle in 0..MOST_LEFT as u64 + 3 {
            unused.extend(book.finish_target(
                UI,
                &TargetWork { handle: 1000 + handle, place: None, sizes: vec![], ..work },
                Some("x"),
                false,
                0,
            ));
        }
        assert_eq!((book.left.len(), unused.len()), (MOST_LEFT, 3));
        assert_eq!(book.forget_thread(UI).len(), MOST_LEFT);
        assert_eq!(book.counts().targets, 0);
    }

    #[test]
    fn windows_are_counted_once() {
        let mut book = Book::new();
        taskbar(&mut book);
        for mut work in book.target_work(UI, false) {
            work.place = Some(Place { window: 77, by_size: None });
            book.take_target(work.handle, UI);
            book.finish_target(UI, &work, None, true, if work.stroke { -7 } else { 0 });
        }
        let counts = book.counts();
        assert_eq!((counts.targets, counts.applied, counts.mapped, counts.windows, counts.result), (2, 1, 2, 1, -7));
    }
}

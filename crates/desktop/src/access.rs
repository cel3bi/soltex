//! What screen readers and other assistive tools see: UI Automation over a copy of what is drawn.
//!
//! They ask from threads of their own, so an element only reads the shared [`Tree`], and what it is told to do is
//! posted to its window.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, IExpandCollapseProvider,
    IExpandCollapseProvider_Impl, IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderFragment, IRawElementProviderFragment_Impl,
    IRawElementProviderFragmentRoot, IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple, IRawElementProviderSimple_Impl,
    IScrollItemProvider, IScrollItemProvider_Impl, ISelectionItemProvider, ISelectionItemProvider_Impl, ISelectionProvider,
    ISelectionProvider_Impl, NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_LastChild, NavigateDirection_NextSibling,
    NavigateDirection_Parent, NavigateDirection_PreviousSibling, ProviderOptions, ProviderOptions_ServerSideProvider,
    StructureChangeType_ChildrenInvalidated, UIA_AutomationFocusChangedEventId, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE, UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsKeyboardFocusablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_PaneControlTypeId, UIA_PositionInSetPropertyId, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId, UIA_SelectionPatternId,
    UIA_SizeOfSetPropertyId, UIA_TextControlTypeId, UiaAppendRuntimeId, UiaClientsAreListening, UiaHostProviderFromHwnd,
    UiaRaiseAutomationEvent, UiaRaiseStructureChangedEvent, UiaRect, UiaReturnRawElementProvider,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{BOOL, BSTR, Error, IUnknown, Interface, Result, implement};

use crate::layout::Pixels;

/// Posted to a box's window: an [`Ask`] and the key of the item it is about.
pub(crate) const ASK: u32 = WM_APP + 20;

/// What an assistive tool asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    Focus = 1,
    /// Roll up or down, or open an item.
    Press,
    RollUp,
    RollDown,
    /// Bring an item into view.
    Reveal,
}

impl Ask {
    pub fn read(message: WPARAM) -> Option<Self> {
        [Self::Focus, Self::Press, Self::RollUp, Self::RollDown, Self::Reveal].into_iter().find(|ask| *ask as usize == message.0)
    }
}

/// The key of a group's header in an [`ASK`]. Items have their own, from 1 up.
pub(crate) const HEADER_KEY: i32 = 0;

/// An item of a group, or a line of a widget.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Part {
    /// Stays with the item while it is shown.
    pub key: i32,
    pub name: String,
    pub help: String,
    pub rect: Pixels,
    pub in_view: bool,
}

/// A box as it is on the screen now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tree {
    pub window: isize,
    pub name: String,
    pub rect: Pixels,
    /// A group's header; widgets have none.
    pub header: Option<(String, Pixels)>,
    pub rolled: bool,
    pub parts: Vec<Part>,
    /// The key of what the keyboard is on.
    pub spot: Option<i32>,
    pub focused: bool,
}

pub(crate) type Shared = Arc<Mutex<Tree>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Root,
    Header,
    List,
    Part(i32),
}

impl Tree {
    fn children(&self, node: Node) -> Vec<Node> {
        let parts = || self.parts.iter().map(|part| Node::Part(part.key));
        match (node, self.header.is_some()) {
            // A rolled up group is its header.
            (Node::Root, true) if self.rolled => vec![Node::Header],
            (Node::Root, true) => vec![Node::Header, Node::List],
            (Node::Root, false) => parts().collect(),
            (Node::List, _) => parts().collect(),
            _ => vec![],
        }
    }

    fn parent(&self, node: Node) -> Option<Node> {
        match node {
            Node::Root => None,
            Node::Part(_) if self.header.is_some() => Some(Node::List),
            _ => Some(Node::Root),
        }
    }

    fn part(&self, key: i32) -> Option<&Part> {
        self.parts.iter().find(|part| part.key == key)
    }

    fn step(&self, node: Node, direction: NavigateDirection) -> Option<Node> {
        let beside = |by: isize| {
            let siblings = self.children(self.parent(node)?);
            let at = siblings.iter().position(|sibling| *sibling == node)?;
            siblings.get(at.checked_add_signed(by)?).copied()
        };
        #[allow(non_upper_case_globals)]
        match direction {
            NavigateDirection_Parent => self.parent(node),
            NavigateDirection_FirstChild => self.children(node).first().copied(),
            NavigateDirection_LastChild => self.children(node).last().copied(),
            NavigateDirection_NextSibling => beside(1),
            NavigateDirection_PreviousSibling => beside(-1),
            _ => None,
        }
    }

    fn rect(&self, node: Node) -> Option<Pixels> {
        match node {
            Node::Root => Some(self.rect),
            Node::Header => self.header.as_ref().map(|(_, rect)| *rect),
            Node::List => self.header.as_ref().map(|(_, header)| Pixels { top: header.bottom, ..self.rect }),
            Node::Part(key) => self.part(key).map(|part| part.rect),
        }
    }

    fn at(&self, point: (i32, i32)) -> Node {
        let within = |node: &Node| self.rect(*node).is_some_and(|rect| rect.contains(point));
        let part = self.parts.iter().filter(|part| part.in_view && !self.rolled).map(|part| Node::Part(part.key)).find(within);
        part.or(Some(Node::Header).filter(within)).unwrap_or(Node::Root)
    }

    fn focus(&self) -> Option<Node> {
        let spot = self.spot.filter(|_| self.focused)?;
        if self.header.is_some() && spot == HEADER_KEY { Some(Node::Header) } else { self.part(spot).map(|part| Node::Part(part.key)) }
    }
}

fn lock(tree: &Shared) -> MutexGuard<'_, Tree> {
    tree.lock().unwrap_or_else(PoisonError::into_inner)
}

fn gone() -> Error {
    Error::from_hresult(windows::core::HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// What COM calls "nothing, and no error".
fn nothing() -> Error {
    Error::empty()
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IInvokeProvider,
    IExpandCollapseProvider,
    ISelectionProvider,
    ISelectionItemProvider,
    IScrollItemProvider
)]
struct Element {
    tree: Shared,
    node: Node,
}

impl Element {
    fn fragment(&self, node: Node) -> IRawElementProviderFragment {
        Self { tree: self.tree.clone(), node }.into()
    }

    fn key(&self) -> i32 {
        if let Node::Part(key) = self.node { key } else { HEADER_KEY }
    }

    fn ask(&self, ask: Ask) -> Result<()> {
        let window = HWND(lock(&self.tree).window as *mut _);
        unsafe { PostMessageW(Some(window), ASK, WPARAM(ask as usize), LPARAM(self.key() as isize)) }.map_err(|_| gone())
    }

    /// Items open; the lines of a widget only say something.
    fn is_item(&self, tree: &Tree) -> bool {
        matches!(self.node, Node::Part(_)) && tree.header.is_some()
    }

    fn control(&self, tree: &Tree) -> UIA_CONTROLTYPE_ID {
        match self.node {
            Node::Root if tree.header.is_some() => UIA_GroupControlTypeId,
            Node::Root => UIA_PaneControlTypeId,
            Node::Header => UIA_ButtonControlTypeId,
            Node::List => UIA_ListControlTypeId,
            Node::Part(_) if tree.header.is_some() => UIA_ListItemControlTypeId,
            Node::Part(_) => UIA_TextControlTypeId,
        }
    }
}

/// An array of numbers for UI Automation, which frees it.
fn numbers(values: &[i32]) -> *mut SAFEARRAY {
    unsafe {
        let array = SafeArrayCreateVector(VT_I4, 0, values.len() as u32);
        for (index, value) in (0_i32..).zip(values).take_while(|_| !array.is_null()) {
            let _ = SafeArrayPutElement(array, &index, (value as *const i32).cast());
        }
        array
    }
}

impl IRawElementProviderSimple_Impl for Element_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let item = self.is_item(&lock(&self.tree));
        #[allow(non_upper_case_globals)]
        let supported = match pattern {
            UIA_InvokePatternId => item || self.node == Node::Header,
            UIA_ExpandCollapsePatternId => self.node == Node::Header,
            UIA_SelectionPatternId => self.node == Node::List,
            UIA_SelectionItemPatternId | UIA_ScrollItemPatternId => item,
            _ => false,
        };
        if supported { self.fragment(self.node).cast() } else { Err(nothing()) }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let tree = lock(&self.tree);
        let part = if let Node::Part(key) = self.node { Some(tree.part(key).ok_or_else(gone)?) } else { None };
        let text = |text: &str| VARIANT::from(BSTR::from(text));
        #[allow(non_upper_case_globals)]
        Ok(match property {
            UIA_NamePropertyId => text(match self.node {
                Node::Root => &tree.name,
                Node::Header => tree.header.as_ref().map_or("", |(title, _)| title),
                Node::List => "Items",
                Node::Part(_) => part.map_or("", |part| &part.name),
            }),
            UIA_HelpTextPropertyId if part.is_some_and(|part| !part.help.is_empty()) => text(part.map_or("", |part| &part.help)),
            UIA_ControlTypePropertyId => VARIANT::from(self.control(&tree).0),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(self.node == Node::Header || self.is_item(&tree)),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(tree.focus() == Some(self.node)),
            UIA_IsOffscreenPropertyId => VARIANT::from(part.is_some_and(|part| !part.in_view)),
            UIA_PositionInSetPropertyId if self.is_item(&tree) => {
                VARIANT::from(tree.parts.iter().position(|other| Some(other) == part).map_or(0, |at| at as i32 + 1))
            }
            UIA_SizeOfSetPropertyId if self.is_item(&tree) => VARIANT::from(tree.parts.len() as i32),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.node != Node::Root {
            return Err(nothing());
        }
        let window = lock(&self.tree).window;
        unsafe { UiaHostProviderFromHwnd(HWND(window as *mut _)) }
    }
}

impl IRawElementProviderFragment_Impl for Element_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let next = lock(&self.tree).step(self.node, direction);
        next.map(|node| self.fragment(node)).ok_or_else(nothing)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let own = match self.node {
            // The window's own id.
            Node::Root => return Ok(std::ptr::null_mut()),
            Node::Header => -1,
            Node::List => -2,
            Node::Part(key) => key,
        };
        Ok(numbers(&[UiaAppendRuntimeId as i32, own]))
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let rect = lock(&self.tree).rect(self.node).ok_or_else(gone)?;
        Ok(UiaRect { left: rect.left.into(), top: rect.top.into(), width: rect.width().into(), height: rect.height().into() })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        self.ask(Ask::Focus)
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Element { tree: self.tree.clone(), node: Node::Root }.into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Element_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let node = lock(&self.tree).at((x as i32, y as i32));
        Ok(self.fragment(node))
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let node = lock(&self.tree).focus();
        node.map(|node| self.fragment(node)).ok_or_else(nothing)
    }
}

impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> Result<()> {
        self.ask(Ask::Press)
    }
}

impl IExpandCollapseProvider_Impl for Element_Impl {
    fn Expand(&self) -> Result<()> {
        self.ask(Ask::RollDown)
    }

    fn Collapse(&self) -> Result<()> {
        self.ask(Ask::RollUp)
    }

    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        Ok(if lock(&self.tree).rolled { ExpandCollapseState_Collapsed } else { ExpandCollapseState_Expanded })
    }
}

impl ISelectionProvider_Impl for Element_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let selected = {
            let tree = lock(&self.tree);
            tree.spot.filter(|key| *key != HEADER_KEY && tree.part(*key).is_some())
        };
        unsafe {
            let array = SafeArrayCreateVector(VT_UNKNOWN, 0, u32::from(selected.is_some()));
            if let Some(key) = selected.filter(|_| !array.is_null()) {
                let element: IRawElementProviderSimple = Element { tree: self.tree.clone(), node: Node::Part(key) }.into();
                // The array takes a reference of its own.
                if let Err(error) = SafeArrayPutElement(array, &0, element.as_raw()) {
                    let _ = SafeArrayDestroy(array);
                    return Err(error);
                }
            }
            Ok(array)
        }
    }

    fn CanSelectMultiple(&self) -> Result<BOOL> {
        Ok(false.into())
    }

    fn IsSelectionRequired(&self) -> Result<BOOL> {
        Ok(false.into())
    }
}

impl ISelectionItemProvider_Impl for Element_Impl {
    fn Select(&self) -> Result<()> {
        self.ask(Ask::Focus)
    }

    fn AddToSelection(&self) -> Result<()> {
        self.ask(Ask::Focus)
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        Ok(())
    }

    fn IsSelected(&self) -> Result<BOOL> {
        Ok((lock(&self.tree).spot == Some(self.key())).into())
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        Ok(Element { tree: self.tree.clone(), node: Node::List }.into())
    }
}

impl IScrollItemProvider_Impl for Element_Impl {
    fn ScrollIntoView(&self) -> Result<()> {
        self.ask(Ask::Reveal)
    }
}

/// Answers a window's `WM_GETOBJECT`.
pub(crate) fn answer(tree: &Shared, window: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let root: IRawElementProviderSimple = Element { tree: tree.clone(), node: Node::Root }.into();
    unsafe { UiaReturnRawElementProvider(window, wparam, lparam, &root) }
}

/// Lets go of what assistive tools hold of a window that is closing.
pub(crate) fn release(window: HWND) {
    unsafe {
        UiaReturnRawElementProvider(window, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
    }
}

/// Puts the box as it is now in the shared copy, and tells screen readers what they should say.
pub(crate) fn update(shared: &Shared, now: Tree) {
    let before = std::mem::replace(&mut *lock(shared), now.clone());
    if !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    let element = |node: Node| -> IRawElementProviderSimple { Element { tree: shared.clone(), node }.into() };
    let keys = |tree: &Tree| tree.parts.iter().map(|part| part.key).collect::<Vec<_>>();
    unsafe {
        if now.header.is_some() && (keys(&before) != keys(&now) || before.rolled != now.rolled) {
            let _ = UiaRaiseStructureChangedEvent(&element(Node::Root), StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0);
        }
        let focus = now.focus();
        if let Some(node) = focus.filter(|_| focus != before.focus()) {
            let _ = UiaRaiseAutomationEvent(&element(node), UIA_AutomationFocusChangedEventId);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::{SafeArrayGetElement, SafeArrayGetUBound};

    fn part(key: i32, name: &str, top: i32) -> Part {
        Part { key, name: name.into(), help: format!("C:\\{name}"), rect: Pixels::new(10, top, 80, 78), in_view: top < 200 }
    }

    fn group() -> Shared {
        Arc::new(Mutex::new(Tree {
            name: "Desktop group Work".into(),
            rect: Pixels::new(0, 0, 280, 220),
            header: Some(("Work".into(), Pixels::new(0, 0, 280, 34))),
            parts: vec![part(4, "a", 34), part(9, "b", 112), part(5, "c", 210)],
            spot: Some(9),
            focused: true,
            ..Default::default()
        }))
    }

    fn root(tree: &Shared) -> IRawElementProviderFragment {
        Element { tree: tree.clone(), node: Node::Root }.into()
    }

    fn name(element: &IRawElementProviderFragment) -> String {
        property(element, UIA_NamePropertyId).to_string()
    }

    fn property(element: &IRawElementProviderFragment, id: UIA_PROPERTY_ID) -> VARIANT {
        unsafe { element.cast::<IRawElementProviderSimple>().unwrap().GetPropertyValue(id).unwrap() }
    }

    fn walk(element: &IRawElementProviderFragment, depth: usize, found: &mut Vec<String>) {
        found.push(format!("{}{} {}", " ".repeat(depth), property(element, UIA_ControlTypePropertyId), name(element)));
        let mut child = unsafe { element.Navigate(NavigateDirection_FirstChild) }.ok();
        while let Some(this) = child {
            walk(&this, depth + 1, found);
            child = unsafe { this.Navigate(NavigateDirection_NextSibling) }.ok();
        }
    }

    #[test]
    fn a_group_is_a_header_and_a_list() {
        let tree = group();
        let mut found = vec![];
        walk(&root(&tree), 0, &mut found);
        assert_eq!(found, ["50026 Desktop group Work", " 50000 Work", " 50008 Items", "  50007 a", "  50007 b", "  50007 c"]);
        lock(&tree).rolled = true;
        found.clear();
        walk(&root(&tree), 0, &mut found);
        assert_eq!(found.len(), 2, "rolled up, only the header is there");
    }

    #[test]
    fn items_say_where_and_what_they_are() {
        let tree = group();
        let root = root(&tree);
        unsafe {
            let fragments: IRawElementProviderFragmentRoot = root.cast().unwrap();
            let focus = fragments.GetFocus().unwrap();
            assert_eq!(name(&focus), "b");
            assert_eq!(property(&focus, UIA_PositionInSetPropertyId).to_string(), "2");
            assert_eq!(property(&focus, UIA_SizeOfSetPropertyId).to_string(), "3");
            assert_eq!(property(&focus, UIA_HelpTextPropertyId).to_string(), "C:\\b");
            assert_eq!(name(&fragments.ElementProviderFromPoint(20.0, 40.0).unwrap()), "a");
            assert_eq!(name(&fragments.ElementProviderFromPoint(20.0, 5.0).unwrap()), "Work");
            assert_eq!(name(&fragments.ElementProviderFromPoint(20.0, 215.0).unwrap()), "Desktop group Work", "out of view");
            let rect = focus.BoundingRectangle().unwrap();
            assert_eq!((rect.left, rect.top, rect.width, rect.height), (10.0, 112.0, 80.0, 78.0));

            let id = focus.GetRuntimeId().unwrap();
            assert_eq!(SafeArrayGetUBound(id, 1).unwrap(), 1);
            let mut own = 0_i32;
            SafeArrayGetElement(id, &1, (&raw mut own).cast()).unwrap();
            assert_eq!(own, 9);
            let _ = SafeArrayDestroy(id);

            let simple: IRawElementProviderSimple = focus.cast().unwrap();
            let selected = simple.GetPatternProvider(UIA_SelectionItemPatternId).unwrap().cast::<ISelectionItemProvider>().unwrap();
            assert!(selected.IsSelected().unwrap().as_bool());
            assert!(simple.GetPatternProvider(UIA_ExpandCollapsePatternId).is_err());
            let list = selected.SelectionContainer().unwrap();
            let array = list.cast::<ISelectionProvider>().unwrap().GetSelection().unwrap();
            assert_eq!(SafeArrayGetUBound(array, 1).unwrap(), 0);
            let _ = SafeArrayDestroy(array);

            let header = root.Navigate(NavigateDirection_FirstChild).unwrap();
            let simple: IRawElementProviderSimple = header.cast().unwrap();
            let rolls = simple.GetPatternProvider(UIA_ExpandCollapsePatternId).unwrap().cast::<IExpandCollapseProvider>().unwrap();
            assert_eq!(rolls.ExpandCollapseState().unwrap(), ExpandCollapseState_Expanded);

            // The item goes away while someone holds it.
            lock(&tree).parts.remove(1);
            assert!(focus.BoundingRectangle().is_err());
            assert!(fragments.GetFocus().is_err());
        }
    }

    #[test]
    fn a_widget_is_its_lines() {
        let tree: Shared = Arc::new(Mutex::new(Tree {
            name: "Clock widget".into(),
            rect: Pixels::new(0, 0, 212, 110),
            parts: vec![part(1, "10:42", 12), part(2, "Friday", 70)],
            ..Default::default()
        }));
        let mut found = vec![];
        walk(&root(&tree), 0, &mut found);
        assert_eq!(found, ["50033 Clock widget", " 50020 10:42", " 50020 Friday"]);
        for ask in [Ask::Focus, Ask::Press, Ask::RollUp, Ask::RollDown, Ask::Reveal] {
            assert_eq!(Ask::read(WPARAM(ask as usize)), Some(ask));
        }
        assert_eq!(Ask::read(WPARAM(99)), None);
    }
}

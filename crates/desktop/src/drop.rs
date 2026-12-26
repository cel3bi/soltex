//! Dragging items out of groups and dropping files on them.
//!
//! A list takes links to files: they stay where they are. A folder takes what File Explorer's own window of it would,
//! with the same rules for copying and moving.

use std::cell::RefCell;

use soltex_win::{from_wide, wide};
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
    RegisterDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFUIObject, CLSID_DragDropHelper, DragQueryFileW, HDROP, IDropTargetHelper, IShellItem,
    SHCreateItemFromParsingName, SHDoDragDrop,
};
use windows::core::{PCWSTR, Ref, Result, implement};

use crate::desk;
use crate::model::same_path;

/// Where dropped files go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Into {
    List,
    Folder(String),
}

/// What is over a group right now.
#[derive(Default)]
enum Over {
    #[default]
    Nothing,
    Files,
    /// The folder's own target decides.
    Folder(IDropTarget),
}

thread_local! {
    /// Kept with the thread of the windows, the only one these may be used on. One thing is dragged at a time.
    static OVER: RefCell<Over> = const { RefCell::new(Over::Nothing) };
    /// Shows the picture of what is dragged. Made for the first drag.
    static HELPER: RefCell<Option<IDropTargetHelper>> = const { RefCell::new(None) };
}

/// Lets go of what belongs to the thread before it leaves COM.
pub(crate) fn end() {
    std::mem::drop((OVER.take(), HELPER.take()));
}

fn helper() -> Option<IDropTargetHelper> {
    HELPER.with(|helper| {
        let mut helper = helper.borrow_mut();
        if helper.is_none() {
            *helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
        }
        helper.clone()
    })
}

#[implement(IDropTarget, Agile = false)]
struct Target {
    window: isize,
    id: usize,
}

/// Lets files be dropped on the window of a group. Taken back with `RevokeDragDrop`.
pub(crate) fn register(window: HWND, id: usize) {
    // Without it files can't be dropped, but everything else works.
    let _ = unsafe { RegisterDragDrop(window, &target(window, id)) };
}

pub(crate) fn target(window: HWND, id: usize) -> IDropTarget {
    Target { window: window.0 as isize, id }.into()
}

fn item(path: &str) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide(path).as_ptr()), None) }
}

/// A file as something to drag.
pub(crate) fn data(path: &str) -> Result<IDataObject> {
    unsafe { item(path)?.BindToHandler(None, &BHID_DataObject) }
}

const FILES: FORMATETC =
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };

/// The files a data object holds.
pub(crate) fn paths(data: &IDataObject) -> Vec<String> {
    unsafe {
        let Ok(mut medium) = data.GetData(&FILES) else { return Vec::new() };
        let files = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(files, u32::MAX, None);
        let path = |index: u32| {
            let mut buffer = vec![0_u16; DragQueryFileW(files, index, None) as usize + 1];
            let length = DragQueryFileW(files, index, Some(&mut buffer));
            (length > 0).then(|| from_wide(&buffer))
        };
        let paths = (0..count).filter_map(path).collect();
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// What a list does with files: it only remembers where they are. Never a move, after which the source would delete
/// them.
fn listed(allowed: DROPEFFECT) -> DROPEFFECT {
    if allowed.0 & DROPEFFECT_LINK.0 != 0 {
        DROPEFFECT_LINK
    } else if allowed.0 & DROPEFFECT_COPY.0 != 0 {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    }
}

impl Target {
    /// Asks whoever decides. `effect` comes with what the source allows and leaves with what a drop would do.
    fn decide(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) {
        if effect.is_null() {
            return;
        }
        // SAFETY: OLE passes a number that is ours to change.
        let effect = unsafe { &mut *effect };
        let folder = OVER.with_borrow(|over| match over {
            Over::Nothing => Err(DROPEFFECT_NONE),
            Over::Files => Err(listed(*effect)),
            Over::Folder(folder) => Ok(folder.clone()),
        });
        let folder = match folder {
            Ok(folder) => folder,
            Err(own) => return *effect = own,
        };
        if unsafe { folder.DragOver(keys, *at, effect) }.is_err() {
            *effect = DROPEFFECT_NONE;
        }
    }

    fn enter(&self, data: &IDataObject, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) {
        let into = desk::with(|desk| desk.accepts(self.id)).flatten();
        let over = match into {
            Some(Into::List) if unsafe { data.QueryGetData(&FILES) }.is_ok() => Over::Files,
            Some(Into::Folder(folder)) => {
                let target = item(&folder).and_then(|item| unsafe { item.BindToHandler::<_, IDropTarget>(None, &BHID_SFUIObject) });
                match target {
                    Ok(target) => {
                        // Looks at the same answer it gives below, so a copy keeps what the source allows.
                        let mut asked = if effect.is_null() { DROPEFFECT_NONE } else { unsafe { *effect } };
                        let entered = unsafe { target.DragEnter(data, keys, *at, &mut asked) };
                        if entered.is_ok() { Over::Folder(target) } else { Over::Nothing }
                    }
                    Err(_) => Over::Nothing,
                }
            }
            _ => Over::Nothing,
        };
        OVER.set(over);
        self.decide(keys, at, effect);
    }

    fn shine(&self, effect: *mut DROPEFFECT) {
        let on = !effect.is_null() && unsafe { *effect } != DROPEFFECT_NONE;
        desk::act(|desk| desk.dropping(self.id, on));
    }
}

fn point(at: &POINTL) -> POINT {
    POINT { x: at.x, y: at.y }
}

fn result(effect: *mut DROPEFFECT) -> DROPEFFECT {
    if effect.is_null() { DROPEFFECT_NONE } else { unsafe { *effect } }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let data = data.ok()?;
        self.enter(data, keys, at, effect);
        self.shine(effect);
        if let Some(helper) = helper() {
            let _ = unsafe { helper.DragEnter(HWND(self.window as *mut _), data, &point(at), result(effect)) };
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.decide(keys, at, effect);
        self.shine(effect);
        if let Some(helper) = helper() {
            let _ = unsafe { helper.DragOver(&point(at), result(effect)) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if let Over::Folder(folder) = OVER.take() {
            let _ = unsafe { folder.DragLeave() };
        }
        desk::act(|desk| desk.dropping(self.id, false));
        if let Some(helper) = helper() {
            let _ = unsafe { helper.DragLeave() };
        }
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let data = data.ok()?;
        if let Some(helper) = helper() {
            let _ = unsafe { helper.Drop(data, &point(at), result(effect)) };
        }
        desk::act(|desk| desk.dropping(self.id, false));
        match OVER.take() {
            Over::Folder(folder) => unsafe { folder.Drop(data, keys, *at, effect) },
            Over::Files => {
                let files = paths(data);
                if !effect.is_null() {
                    unsafe { *effect = listed(*effect) };
                }
                desk::act(|desk| desk.dropped(self.id, files));
                Ok(())
            }
            Over::Nothing => {
                if !effect.is_null() {
                    unsafe { *effect = DROPEFFECT_NONE };
                }
                Ok(())
            }
        }
    }
}

/// Lets the person drag an item somewhere; returns once it was dropped. Out of a folder a file can be moved, out of a
/// list, which is no more than a list, it can't.
pub(crate) fn drag(window: HWND, path: &str, folder: Option<&str>) {
    let own =
        folder.is_some_and(|folder| std::path::Path::new(path).parent().is_some_and(|parent| same_path(&parent.to_string_lossy(), folder)));
    let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 | if own { DROPEFFECT_MOVE.0 } else { 0 });
    let _ = data(path).and_then(|data| unsafe { SHDoDragDrop(Some(window), &data, None, allowed) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::tests::Folder;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    #[test]
    fn a_list_never_takes_a_file_away() {
        let all = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 | DROPEFFECT_MOVE.0);
        assert_eq!(listed(all), DROPEFFECT_LINK);
        assert_eq!(listed(DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0)), DROPEFFECT_COPY);
        assert_eq!(listed(DROPEFFECT_MOVE), DROPEFFECT_NONE);
    }

    #[test]
    fn files_are_read_from_what_is_dragged() {
        let folder = Folder::new();
        let file = folder.file("übung.txt");
        unsafe {
            OleInitialize(None).unwrap();
            {
                let data = data(&file).unwrap();
                assert!(data.QueryGetData(&FILES).is_ok());
                let found = paths(&data);
                assert!(found.len() == 1 && same_path(&found[0], &file), "{found:?}");
            }
            OleUninitialize();
        }
    }
}

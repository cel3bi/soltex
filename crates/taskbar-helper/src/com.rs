//! What Windows calls: the class it creates to attach this DLL, and the callback for changes of the visual tree. Fixed
//! objects without a reference count, because the DLL stays loaded.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_core::{GUID, HRESULT, IUnknown, Interface};

use crate::abi::{
    ADDED, CLSID_TAP, IID_VISUAL_TREE_SERVICE_CALLBACK, IID_VISUAL_TREE_SERVICE_CALLBACK2, IXamlDiagnostics, ParentChildRelation, REMOVED,
    VisualElement,
};
use crate::book::Added;
use crate::guard::guarded;
use crate::{pass, worker};

const S_OK: HRESULT = HRESULT(0);
const S_FALSE: HRESULT = HRESULT(1);
const E_FAIL: HRESULT = HRESULT(0x8000_4005_u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x8000_4003_u32 as i32);
const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
const CLASS_E_NOAGGREGATION: HRESULT = HRESULT(0x8004_0110_u32 as i32);
const CLASS_E_CLASSNOTAVAILABLE: HRESULT = HRESULT(0x8004_0111_u32 as i32);

const IID_CLASS_FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
const IID_OBJECT_WITH_SITE: GUID = GUID::from_u128(0xfc4801a3_2ba9_11cf_a229_00aa003d7352);

type Query = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type Count = unsafe extern "system" fn(*mut c_void) -> u32;

#[repr(C)]
struct Object<T: 'static>(&'static T);

#[repr(C)]
struct FactoryTable {
    query: Query,
    add_ref: Count,
    release: Count,
    create: unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    lock: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
}

#[repr(C)]
struct SiteTable {
    query: Query,
    add_ref: Count,
    release: Count,
    set_site: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_site: Query,
}

#[repr(C)]
struct WatcherTable {
    query: Query,
    add_ref: Count,
    release: Count,
    tree_change: unsafe extern "system" fn(*mut c_void, ParentChildRelation, VisualElement, i32) -> HRESULT,
    state_change: unsafe extern "system" fn(*mut c_void, u64, i32, *const u16) -> HRESULT,
}

static FACTORY: Object<FactoryTable> =
    Object(&FactoryTable { query: factory_query, add_ref, release, create: factory_create, lock: factory_lock });
static TAP: Object<SiteTable> = Object(&SiteTable { query: tap_query, add_ref, release, set_site: tap_set_site, get_site: tap_get_site });
static WATCHER: Object<WatcherTable> =
    Object(&WatcherTable { query: watcher_query, add_ref, release, tree_change: watcher_tree_change, state_change: watcher_state_change });

/// The callback for changes of the visual tree.
pub fn watcher() -> *mut c_void {
    pointer(&WATCHER)
}

fn pointer<T>(object: &'static Object<T>) -> *mut c_void {
    std::ptr::from_ref(object).cast_mut().cast()
}

/// Windows' access to the XAML of this process, never released.
static DIAGNOSTICS: AtomicPtr<IXamlDiagnostics> = AtomicPtr::new(std::ptr::null_mut());

pub fn diagnostics() -> Option<&'static IXamlDiagnostics> {
    // SAFETY: null, or a value `set_diagnostics` leaked.
    unsafe { DIAGNOSTICS.load(Ordering::Acquire).as_ref() }
}

pub fn set_diagnostics(diagnostics: IXamlDiagnostics) {
    DIAGNOSTICS.store(Box::leak(Box::new(diagnostics)), Ordering::Release);
}

/// Windows asks for the class it was told to attach.
///
/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(class: *const GUID, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if object.is_null() {
        return E_POINTER;
    }
    unsafe {
        *object = std::ptr::null_mut();
        if class.is_null() || *class != CLSID_TAP {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        factory_query(pointer(&FACTORY), interface, object)
    }
}

/// Never: XAML holds on to this DLL.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

/// Answers QueryInterface for a fixed object that has the given interfaces.
///
/// # Safety
/// `interface` and `object` come from a QueryInterface call.
unsafe fn query(this: *mut c_void, known: &[GUID], interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if object.is_null() || interface.is_null() {
        return E_POINTER;
    }
    unsafe {
        let found = *interface == IUnknown::IID || known.contains(&*interface);
        *object = if found { this } else { std::ptr::null_mut() };
        if found { S_OK } else { E_NOINTERFACE }
    }
}

unsafe extern "system" fn add_ref(_: *mut c_void) -> u32 {
    2
}

unsafe extern "system" fn release(_: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn factory_query(this: *mut c_void, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    unsafe { query(this, &[IID_CLASS_FACTORY], interface, object) }
}

unsafe extern "system" fn factory_create(_: *mut c_void, outer: *mut c_void, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if object.is_null() {
        return E_POINTER;
    }
    unsafe {
        *object = std::ptr::null_mut();
        if !outer.is_null() {
            return CLASS_E_NOAGGREGATION;
        }
        tap_query(pointer(&TAP), interface, object)
    }
}

unsafe extern "system" fn factory_lock(_: *mut c_void, _: i32) -> HRESULT {
    S_OK
}

unsafe extern "system" fn tap_query(this: *mut c_void, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    unsafe { query(this, &[IID_OBJECT_WITH_SITE], interface, object) }
}

/// Windows hands over its access to XAML: the helper starts.
unsafe extern "system" fn tap_set_site(_: *mut c_void, site: *mut c_void) -> HRESULT {
    // SAFETY: a valid object or null, borrowed for this call.
    match unsafe { IUnknown::from_raw_borrowed(&site) } {
        Some(site) => guarded(E_FAIL, || worker::start(site).err().unwrap_or(S_OK)),
        None => S_OK,
    }
}

unsafe extern "system" fn tap_get_site(_: *mut c_void, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if object.is_null() || interface.is_null() {
        return E_POINTER;
    }
    unsafe {
        *object = std::ptr::null_mut();
        diagnostics().map_or(E_FAIL, |diagnostics| diagnostics.query(interface, object))
    }
}

unsafe extern "system" fn watcher_query(this: *mut c_void, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    unsafe { query(this, &[IID_VISUAL_TREE_SERVICE_CALLBACK, IID_VISUAL_TREE_SERVICE_CALLBACK2], interface, object) }
}

unsafe extern "system" fn watcher_tree_change(
    _: *mut c_void,
    relation: ParentChildRelation,
    element: VisualElement,
    change: i32,
) -> HRESULT {
    guarded((), || match change {
        ADDED => {
            // SAFETY: strings of the caller, valid during this call.
            let (type_name, name) = unsafe { (text(element.type_name), text(element.name)) };
            pass::element_added(&Added { handle: element.handle, parent: relation.parent, type_name, name, thread: pass::this_thread() });
        }
        REMOVED => pass::element_removed(element.handle),
        _ => {}
    });
    S_OK
}

unsafe extern "system" fn watcher_state_change(_: *mut c_void, _: u64, _: i32, _: *const u16) -> HRESULT {
    S_OK
}

/// A string up to its zero, or as far as any type or element name goes.
///
/// # Safety
/// `text` is null or points to a string that ends in a zero and lives as long as the answer is used.
unsafe fn text<'a>(text: *const u16) -> &'a [u16] {
    const MOST: usize = 1024;
    if text.is_null() {
        return &[];
    }
    unsafe {
        let mut length = 0;
        while length < MOST && *text.add(length) != 0 {
            length += 1;
        }
        std::slice::from_raw_parts(text, length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_class_gives_out_the_tap() {
        unsafe {
            let mut factory = std::ptr::null_mut();
            assert_eq!(DllGetClassObject(&IUnknown::IID, &IID_CLASS_FACTORY, &mut factory), CLASS_E_CLASSNOTAVAILABLE);
            assert_eq!(DllGetClassObject(&CLSID_TAP, &IID_CLASS_FACTORY, std::ptr::null_mut()), E_POINTER);
            assert_eq!(DllGetClassObject(&CLSID_TAP, &IID_OBJECT_WITH_SITE, &mut factory), E_NOINTERFACE);
            assert!(factory.is_null());
            assert_eq!(DllGetClassObject(&CLSID_TAP, &IID_CLASS_FACTORY, &mut factory), S_OK);
            let mut tap = std::ptr::null_mut();
            assert_eq!(factory_create(factory, factory, &IID_OBJECT_WITH_SITE, &mut tap), CLASS_E_NOAGGREGATION);
            assert_eq!(factory_create(factory, std::ptr::null_mut(), &IID_OBJECT_WITH_SITE, &mut tap), S_OK);
            assert_eq!(tap, pointer(&TAP));
            // Without a site there is nothing to start, and nothing to give back.
            assert_eq!(tap_set_site(tap, std::ptr::null_mut()), S_OK);
            assert_eq!(tap_get_site(tap, &IUnknown::IID, &mut factory), E_FAIL);
            assert_eq!(DllCanUnloadNow(), S_FALSE);
            let mut callback = std::ptr::null_mut();
            assert_eq!(watcher_query(watcher(), &IID_VISUAL_TREE_SERVICE_CALLBACK2, &mut callback), S_OK);
            assert_eq!(callback, watcher());
        }
    }

    #[test]
    fn strings_end_at_their_zero() {
        unsafe {
            assert!(text(std::ptr::null()).is_empty());
            assert_eq!(text(windows_core::w!("Grid").0), [71, 114, 105, 100]);
        }
    }
}

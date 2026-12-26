//! The XAML and XAML diagnostics interfaces this DLL uses, as documented in xamlOM.h and Windows.UI.Xaml.winmd.
//! Methods come in vtable order. An interface used only up to some method ends there.
//!
//! The `interface` attribute of windows-core takes only IUnknown as the base, and most of these have IInspectable.

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows_core::{GUID, HRESULT, IInspectable, IUnknown, Interface};

macro_rules! interfaces {
    ($($iid:literal $name:ident: $base:ident { $(fn $method:ident($($argument:ident: $type:ty),*);)* })*) => {$(
        #[repr(transparent)]
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name($base);

        impl std::ops::Deref for $name {
            type Target = $base;
            fn deref(&self) -> &$base {
                &self.0
            }
        }

        const _: () = {
            #[repr(C)]
            pub struct Table {
                base: <$base as Interface>::Vtable,
                $($method: unsafe extern "system" fn(*mut c_void, $($type),*) -> HRESULT,)*
            }

            // SAFETY: the interface with this id has these methods.
            unsafe impl Interface for $name {
                type Vtable = Table;
                const IID: GUID = GUID::from_u128($iid);
            }

            #[allow(dead_code)] // some are here only for their place
            impl $name {
                $(pub unsafe fn $method(&self, $($argument: $type),*) -> HRESULT {
                    unsafe { (Interface::vtable(self).$method)(self.as_raw(), $($argument),*) }
                })*
            }
        };
    )*};
}

/// Identifies an element for XAML diagnostics.
pub type Handle = u64;

/// {053DF8EC-D4D0-4868-BC22-F1EEFC050065}: this DLL's class, which Windows creates to attach it.
pub const CLSID_TAP: GUID = GUID::from_u128(0x053df8ec_d4d0_4868_bc22_f1eefc050065);

// ---- xamlOM.h ----

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ParentChildRelation {
    pub parent: Handle,
    pub child: Handle,
    pub child_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SourceInfo {
    pub file_name: *const u16,
    pub line_number: u32,
    pub column_number: u32,
    pub char_position: u32,
    pub hash: *const u16,
}

/// The strings belong to the caller.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VisualElement {
    pub handle: Handle,
    pub source: SourceInfo,
    pub type_name: *const u16,
    pub name: *const u16,
    pub child_count: u32,
}

/// VisualMutationType.
pub const ADDED: i32 = 0;
pub const REMOVED: i32 = 1;

pub const IID_VISUAL_TREE_SERVICE_CALLBACK: GUID = GUID::from_u128(0xaa7a8931_80e4_4fec_8f3b_553f87b4966e);
pub const IID_VISUAL_TREE_SERVICE_CALLBACK2: GUID = GUID::from_u128(0xbad9eb88_ae77_4397_b948_5fa2db0a19ea);

interfaces! {
    0x18c9e2b6_3f43_4116_9f2b_ff935d7770d2 IXamlDiagnostics: IUnknown {
        fn GetDispatcher(dispatcher: *mut *mut c_void);
        fn GetUiLayer(layer: *mut *mut c_void);
        fn GetApplication(application: *mut *mut c_void);
        fn GetIInspectableFromHandle(handle: Handle, object: *mut *mut c_void);
    }

    // Its first methods come from IVisualTreeService.
    0x0e79c6e0_85a0_4be8_b41a_655cf1fd19bd IVisualTreeService3: IUnknown {
        fn AdviseVisualTreeChange(callback: *mut c_void);
        fn UnadviseVisualTreeChange(callback: *mut c_void);
    }

    0x3cbcf1bf_2f76_4e9c_96ab_e84b37972554 IDesktopWindowXamlSourceNative: IUnknown {
        fn AttachToWindow(parent: HWND);
        fn get_WindowHandle(window: *mut HWND);
    }

    // ---- Windows.UI.Xaml ----

    0x9891c6bd_534f_4955_b85a_8a8dc0dca602 IXamlReaderStatics: IInspectable {
        fn Load(xaml: *mut c_void, object: *mut *mut c_void);
    }

    0xa73ded29_b4ae_4a81_be85_e690ba0d3b6e ISetter: IInspectable {
        fn get_Property(property: *mut *mut c_void);
        fn put_Property(property: *mut c_void);
        fn get_Value(value: *mut *mut c_void);
    }

    0x5c526665_f60e_4912_af59_5fe0680f089d IDependencyObject: IInspectable {
        fn GetValue(property: *mut c_void, value: *mut *mut c_void);
        fn SetValue(property: *mut c_void, value: *mut c_void);
        fn ClearValue(property: *mut c_void);
        fn ReadLocalValue(property: *mut c_void, value: *mut *mut c_void);
    }

    0x49e5f28f_8259_4d5c_aae0_83d56dbb68d9 IDependencyPropertyStatics: IInspectable {
        fn get_UnsetValue(value: *mut *mut c_void);
    }

    0x516a19a5_c2fd_4a9e_9fd3_9aa42f995a3c IBindingExpression: IInspectable {
        fn get_DataItem(item: *mut *mut c_void);
        fn get_ParentBinding(binding: *mut *mut c_void);
    }

    0x1589a2ab_3d15_49bc_a447_8a5448e58870 IBindingBase: IInspectable {}

    0xe155ef73_95a0_4aab_8c7d_2a47da073c79 IBindingOperationsStatics: IInspectable {
        fn SetBinding(target: *mut c_void, property: *mut c_void, binding: *mut c_void);
    }

    0xa391d09b_4a99_4b7c_9d8d_6fa5d01f6fbf IFrameworkElement: IInspectable {
        fn get_Triggers(value: *mut *mut c_void);
        fn get_Resources(value: *mut *mut c_void);
        fn put_Resources(value: *mut c_void);
        fn get_Tag(value: *mut *mut c_void);
        fn put_Tag(value: *mut c_void);
        fn get_Language(value: *mut *mut c_void);
        fn put_Language(value: *mut c_void);
        fn get_ActualWidth(value: *mut f64);
        fn get_ActualHeight(value: *mut f64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_have_the_documented_layout() {
        assert_eq!((size_of::<ParentChildRelation>(), size_of::<SourceInfo>(), size_of::<VisualElement>()), (24, 32, 64));
        assert_eq!(std::mem::offset_of!(VisualElement, type_name), 40);
        assert_eq!(std::mem::offset_of!(VisualElement, child_count), 56);
    }
}

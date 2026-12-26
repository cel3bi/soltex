//! Changing one property of a XAML element and putting its own value back. Only on the thread the element belongs to.

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows_core::{HRESULT, HSTRING, IInspectable, IUnknown, Interface, h};

use crate::abi::{
    Handle, IBindingBase, IBindingExpression, IBindingOperationsStatics, IDependencyObject, IDependencyPropertyStatics, ISetter,
    IXamlDiagnostics, IXamlReaderStatics,
};
use crate::config;
use crate::log::log;
use crate::settings::{self, Kind, Rule};

pub type Result<T> = std::result::Result<T, HRESULT>;

pub const FAILED: HRESULT = HRESULT(0x8000_4005_u32 as i32); // E_FAIL
const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
const PRESENTATION: &str = "xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation'";

/// A XAML object that is released only on the thread it belongs to. Dropped anywhere else, it is left alone: a
/// reference too many does no harm, a release on the wrong thread would.
pub struct Bound<T> {
    object: ManuallyDrop<T>,
    thread: u32,
}

// SAFETY: the object can be reached, and is released, only on its own thread.
unsafe impl<T> Send for Bound<T> {}

impl<T> Bound<T> {
    fn new(object: T) -> Self {
        Self { object: ManuallyDrop::new(object), thread: unsafe { GetCurrentThreadId() } }
    }

    fn get(&self) -> Option<&T> {
        (self.thread == unsafe { GetCurrentThreadId() }).then_some(&*self.object)
    }
}

impl<T> Drop for Bound<T> {
    fn drop(&mut self) {
        if self.thread == unsafe { GetCurrentThreadId() } {
            // SAFETY: dropped once, here.
            unsafe { ManuallyDrop::drop(&mut self.object) }
        }
    }
}

/// What a property held before it was changed.
struct Original {
    /// Kept alive: XAML gives up what stands for an element outside the tree, and a weak reference with it, while the
    /// element itself may come back.
    element: Bound<IDependencyObject>,
    property: Bound<IInspectable>,
    /// Its local value: a plain one, a binding, or the marker for "none".
    local: Bound<Option<IInspectable>>,
    /// The value it showed, for a local value that cannot be set again, such as a template binding.
    shown: Bound<Option<IInspectable>>,
}

/// A property of an element, changed or about to be.
pub struct Change {
    original: Original,
    /// The value given to it, `None` as long as nothing was.
    ours: Option<Bound<IInspectable>>,
    /// The markup of the brush given to it.
    brush: String,
}

impl Change {
    pub fn is_made(&self) -> bool {
        self.ours.is_some()
    }

    /// Notes what the property holds now, before anything is changed.
    pub fn note(element: &IDependencyObject, property: &IInspectable) -> Result<Self> {
        let property_ptr = property.as_raw();
        let local = object(|out| unsafe { element.ReadLocalValue(property_ptr, out) })?;
        let shown = object(|out| unsafe { element.GetValue(property_ptr, out) })?;
        Ok(Self {
            original: Original {
                element: Bound::new(element.clone()),
                property: Bound::new(property.clone()),
                local: Bound::new(local),
                shown: Bound::new(shown),
            },
            ours: None,
            brush: String::new(),
        })
    }

    /// Gives the property a value of ours.
    fn set(&mut self, value: IInspectable) -> Result<()> {
        let (Some(element), Some(property)) = (self.original.element.get(), self.original.property.get()) else { return Err(WRONG_THREAD) };
        unsafe { element.SetValue(property.as_raw(), value.as_raw()) }.ok_code()?;
        self.ours = Some(Bound::new(value));
        Ok(())
    }

    /// Gives the property a brush, unless it still shows the same one.
    pub fn set_brush(&mut self, markup: String) -> Result<()> {
        if self.is_made() && self.brush == markup && !self.was_replaced() {
            return Ok(());
        }
        self.set(load(&markup)?)?;
        self.brush = markup;
        Ok(())
    }

    /// True when the property no longer holds the value we gave it, because something else set or cleared it since.
    pub fn was_replaced(&self) -> bool {
        let (Some(element), Some(property)) = (self.original.element.get(), self.original.property.get()) else { return false };
        let Some(ours) = self.ours.as_ref().and_then(Bound::get) else { return false };
        object(|out| unsafe { element.ReadLocalValue(property.as_raw(), out) })
            .is_ok_and(|now| now.is_none_or(|now| !same_object(&now, ours)))
    }

    /// Puts the element's own value back: nothing local, clears ours; a binding is attached again; a plain value is set
    /// again; and for anything else (a template binding has no public way back) the exact value it showed before.
    pub fn undo(&mut self) -> Result<()> {
        let original = &self.original;
        let (Some(element), Some(property), Some(local), Some(shown)) =
            (original.element.get(), original.property.get(), original.local.get(), original.shown.get())
        else {
            return Err(WRONG_THREAD);
        };
        let property_ptr = property.as_raw();
        let result = match local {
            None => unsafe { element.ClearValue(property_ptr) }.ok_code(),
            Some(local) if is_unset(local) => unsafe { element.ClearValue(property_ptr) }.ok_code(),
            Some(local) => match rebind(element, property, local) {
                Err(E_NOINTERFACE) => unsafe { element.SetValue(property_ptr, local.as_raw()) }.ok_code().or_else(|error| {
                    let Some(shown) = shown else { return Err(error) };
                    let result = unsafe { element.SetValue(property_ptr, shown.as_raw()) }.ok_code();
                    let kind = local.GetRuntimeClassName().unwrap_or_default().to_string_lossy();
                    log!("restored the shown value (local value was {kind}) hr=0x{:08X}", code(&result));
                    result
                }),
                bound => bound,
            },
        };
        match result {
            Ok(()) => self.ours = None,
            Err(error) => log!("restore style hr=0x{:08X}", error.0),
        }
        result
    }
}

const WRONG_THREAD: HRESULT = HRESULT(0x8001_010E_u32 as i32); // RPC_E_WRONG_THREAD

pub trait Code {
    fn ok_code(self) -> Result<()>;
}

impl Code for HRESULT {
    fn ok_code(self) -> Result<()> {
        if self.0 < 0 { Err(self) } else { Ok(()) }
    }
}

pub fn code<T>(result: &Result<T>) -> i32 {
    result.as_ref().err().map_or(0, |error| error.0)
}

/// Calls a method that returns an object, or none.
fn object(call: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<Option<IInspectable>> {
    let mut raw = std::ptr::null_mut();
    call(&mut raw).ok_code()?;
    // SAFETY: a method that succeeded hands over the reference it returned.
    Ok((!raw.is_null()).then(|| unsafe { IInspectable::from_raw(raw) }))
}

fn some(call: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<IInspectable> {
    object(call)?.ok_or(HRESULT(0x8000_4003_u32 as i32)) // E_POINTER
}

fn factory<T: Interface>(class: &HSTRING) -> Result<T> {
    unsafe { RoGetActivationFactory(class) }.map_err(|error| error.code())
}

fn cast<T: Interface>(object: &impl Interface) -> Result<T> {
    object.cast().map_err(|error| error.code())
}

/// The object an element's handle stands for.
pub fn object_of(diagnostics: &IXamlDiagnostics, handle: Handle) -> Result<IInspectable> {
    some(|out| unsafe { diagnostics.GetIInspectableFromHandle(handle, out) })
}

pub fn element_of(diagnostics: &IXamlDiagnostics, handle: Handle) -> Result<IDependencyObject> {
    cast(&object_of(diagnostics, handle)?)
}

fn same_object(a: &impl Interface, b: &impl Interface) -> bool {
    match (a.cast::<IUnknown>(), b.cast::<IUnknown>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether a local value is the marker XAML has for "none".
fn is_unset(value: &IInspectable) -> bool {
    let unset = factory::<IDependencyPropertyStatics>(h!("Windows.UI.Xaml.DependencyProperty"))
        .and_then(|statics| some(|out| unsafe { statics.get_UnsetValue(out) }));
    unset.is_ok_and(|unset| same_object(&unset, value))
}

/// Attaches the binding a local value came from. `E_NOINTERFACE` when it is not a binding.
fn rebind(element: &IDependencyObject, property: &IInspectable, value: &IInspectable) -> Result<()> {
    let expression: IBindingExpression = cast(value)?;
    // From here on E_NOINTERFACE would be read as "not a binding".
    let attach = || -> Result<()> {
        let binding: IBindingBase = cast(&some(|out| unsafe { expression.get_ParentBinding(out) })?)?;
        let operations: IBindingOperationsStatics = factory(h!("Windows.UI.Xaml.Data.BindingOperations"))?;
        unsafe { operations.SetBinding(element.as_raw(), property.as_raw(), binding.as_raw()) }.ok_code()
    };
    attach().map_err(|error| if error == E_NOINTERFACE { FAILED } else { error })
}

fn load(markup: &str) -> Result<IInspectable> {
    let result = factory::<IXamlReaderStatics>(h!("Windows.UI.Xaml.Markup.XamlReader")).and_then(|reader| {
        let text = HSTRING::from(markup);
        // SAFETY: an HSTRING is the pointer the method takes, and the text outlives the call.
        some(|out| unsafe { reader.Load(std::mem::transmute_copy(&text), out) })
    });
    if result.is_err() || config::current().verbose {
        log!("xaml {markup} hr=0x{:08X}", code(&result));
    }
    result
}

/// The property and the value of a rule, the value in the property's own type: XAML itself reads both, as a setter.
fn load_setter(property: &str, value: &str) -> Result<(IInspectable, IInspectable)> {
    let setter: ISetter = cast(&load(&format!("<Setter {PRESENTATION} Property='{}' Value='{}' />", escape(property), escape(value)))?)?;
    Ok((some(|out| unsafe { setter.get_Property(out) })?, some(|out| unsafe { setter.get_Value(out) })?))
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\'' => escaped.push_str("&apos;"),
            '"' => escaped.push_str("&quot;"),
            _ => escaped.push(letter),
        }
    }
    escaped
}

/// The property of the background rectangles that is changed for the look.
pub fn fill_property() -> Result<IInspectable> {
    load_setter("Shape.Fill", "#00000000").map(|(property, _)| property)
}

/// The markup of the brush for a look; `None` for Windows' own. Each element gets a brush of its own.
pub fn brush(kind: Kind, color: u32) -> Option<String> {
    brush_markup(kind, color, settings::theme_color)
}

fn brush_markup(kind: Kind, color: u32, theme_color: impl FnOnce() -> u32) -> Option<String> {
    let solid = color | 0xFF00_0000;
    // The colour's alpha is the strength of the tint, in thousandths.
    let tint = ((color >> 24) * 1000 + 127) / 255;
    // FallbackColor shows while acrylic cannot be drawn (transparency effects off, energy saver).
    let acrylic = |opacity: &str, fallback: u32, more: &str| {
        format!(
            "<AcrylicBrush {PRESENTATION} BackgroundSource='HostBackdrop' TintColor='#{solid:08X}' TintOpacity='{opacity}' FallbackColor='#{fallback:08X}'{more} />"
        )
    };
    Some(match kind {
        Kind::Windows => return None,
        Kind::Clear => format!("<SolidColorBrush {PRESENTATION} Color='#{color:08X}' />"),
        Kind::Opaque => format!("<SolidColorBrush {PRESENTATION} Color='#{solid:08X}' />"),
        Kind::Acrylic => acrylic(&format!("{}.{:03}", tint / 1000, tint % 1000), solid, ""),
        // No tint and no luminosity layer. It has no colour the user can see, so it falls back to Windows' own.
        Kind::Blur => acrylic("0.000", theme_color(), " TintLuminosityOpacity='0'"),
    })
}

/// Gives an element a rule's value.
pub fn apply_rule(diagnostics: &IXamlDiagnostics, handle: Handle, rule: &Rule) -> Result<Change> {
    let result = element_of(diagnostics, handle).and_then(|element| {
        let (property, value) = load_setter(&rule.property, &rule.value)?;
        let mut change = Change::note(&element, &property)?;
        change.set(value)?;
        Ok(change)
    });
    if result.is_err() || config::current().verbose {
        let text = |units: &[u16]| String::from_utf16_lossy(units);
        log!("style {}#{} {}={} hr=0x{:08X}", text(&rule.type_name), text(&rule.name), rule.property, rule.value, code(&result));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brushes() {
        let markup = |kind, color| brush_markup(kind, color, || 0xFF20_2020);
        assert_eq!(markup(Kind::Windows, 1), None);
        assert_eq!(markup(Kind::Clear, 0x8000_0000).unwrap(), format!("<SolidColorBrush {PRESENTATION} Color='#80000000' />"));
        assert_eq!(markup(Kind::Opaque, 0x40CC_3300).unwrap(), format!("<SolidColorBrush {PRESENTATION} Color='#FFCC3300' />"));
        assert_eq!(
            markup(Kind::Acrylic, 0x8033_6699).unwrap(),
            format!(
                "<AcrylicBrush {PRESENTATION} BackgroundSource='HostBackdrop' TintColor='#FF336699' TintOpacity='0.502' FallbackColor='#FF336699' />"
            )
        );
        assert!(markup(Kind::Acrylic, 0xFF00_0000).unwrap().contains("TintOpacity='1.000'"));
        assert_eq!(
            markup(Kind::Blur, 0xC42B5C).unwrap(),
            format!(
                "<AcrylicBrush {PRESENTATION} BackgroundSource='HostBackdrop' TintColor='#FFC42B5C' TintOpacity='0.000' FallbackColor='#FF202020' TintLuminosityOpacity='0' />"
            )
        );
        assert_eq!(escape(r#"a<b>&'""#), "a&lt;b&gt;&amp;&apos;&quot;");
    }

    #[test]
    fn objects_are_only_released_on_their_thread() {
        struct Counted<'a>(&'a std::sync::atomic::AtomicU32);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let drops = std::sync::atomic::AtomicU32::new(0);
        let bound = Bound::new(Counted(&drops));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                assert!(bound.get().is_none());
                drop(bound);
            });
        });
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 0);
        let bound = Bound::new(Counted(&drops));
        assert!(bound.get().is_some());
        drop(bound);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}

//! The stand-in for Explorer: a process with two windows that look like two taskbars (1200x48 and 800x48), each with a
//! XAML island that has the parts of the taskbar the helper looks for. It reads commands from its input and answers each
//! with one line.
//!
//! The first island has a TaskbarFrame, as the taskbar does; the second has none, so that its size comes from its
//! topmost element. The program does not declare itself DPI-aware, so pixels are XAML's units.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, Write};
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoGetActivationFactory, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::w;
use windows_core::{GUID, HRESULT, HSTRING, IInspectable, Interface};

pub const CLASSES: &str = "SoltexTaskbarTestHost,SoltexTaskbarTestHost2";

const COMMAND: u32 = WM_APP + 1;
/// Methods of IInspectable, before those of the interface itself.
const BASE: usize = 6;

const BACKGROUND: &str = "<Grid x:Name='TaskbarBackground' xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' \
     xmlns:x='http://schemas.microsoft.com/winfx/2006/xaml'><Grid>\
     <Rectangle x:Name='BackgroundFill' Fill='#FF202020' />\
     <Rectangle x:Name='BackgroundStroke' Fill='#FF404040' Height='1' VerticalAlignment='Top' /></Grid></Grid>";

/// The elements for the style rules, among them a part whose corner radius is bound to its template's owner, as in the
/// taskbar's buttons.
fn island_markup(name: &str) -> String {
    format!(
        "<Grid xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' xmlns:x='http://schemas.microsoft.com/winfx/2006/xaml' \
         {name} Background='#FF101010'><Border x:Name='BackgroundHost' />\
         <Border x:Name='StyleHost' HorizontalAlignment='Left' VerticalAlignment='Top'><StackPanel x:Name='StyleScope'>\
         <Border x:Name='Inside' Width='40' Height='4' Background='#FF00FF00' /></StackPanel></Border>\
         <Border x:Name='Outside' Width='40' Height='4' HorizontalAlignment='Right' VerticalAlignment='Top' Background='#FF0000FF' />\
         <ContentControl x:Name='Templated' CornerRadius='3' HorizontalAlignment='Left' VerticalAlignment='Bottom'><ContentControl.Template>\
         <ControlTemplate TargetType='ContentControl'><Border x:Name='TemplatedBorder' Width='10' Height='4' Background='#FFFF00FF' \
         CornerRadius='{{TemplateBinding CornerRadius}}' /></ControlTemplate></ContentControl.Template></ContentControl></Grid>"
    )
}

struct Island {
    window: HWND,
    content: HWND,
    /// Keeps the island alive.
    _source: IInspectable,
    root: IInspectable,
    fill: IInspectable,
    stroke: IInspectable,
    /// Branches out of the tree, by the name of the Border they belong in.
    detached: HashMap<String, IInspectable>,
}

thread_local! {
    static ISLANDS: RefCell<Vec<Island>> = const { RefCell::new(Vec::new()) };
}
static COMMANDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn say(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

// ---- calls by position, from Windows.UI.Xaml.winmd ----

fn interface(object: &impl Interface, id: u128) -> IInspectable {
    let mut found = std::ptr::null_mut();
    unsafe {
        object.query(&GUID::from_u128(id), &mut found).unwrap();
        IInspectable::from_raw(found)
    }
}

fn statics(class: &str, id: u128) -> windows_core::Result<IInspectable> {
    unsafe { RoGetActivationFactory::<windows::Win32::System::WinRT::IActivationFactory>(&HSTRING::from(class)) }
        .map(|factory| interface(&factory, id))
}

fn method<F: Copy>(object: &IInspectable, index: usize) -> F {
    assert_eq!(size_of::<F>(), size_of::<usize>());
    unsafe {
        let table = *object.as_raw().cast::<*const *const c_void>();
        std::mem::transmute_copy(&*table.add(BASE + index))
    }
}

/// `get_X(out)` for a plain value.
fn value<T: Default>(object: &IInspectable, index: usize) -> T {
    let mut value = T::default();
    unsafe { method::<unsafe extern "system" fn(*mut c_void, *mut T) -> HRESULT>(object, index)(object.as_raw(), &mut value) }.unwrap();
    value
}

fn object_at(object: &IInspectable, index: usize) -> Option<IInspectable> {
    let mut raw = std::ptr::null_mut();
    unsafe {
        method::<unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT>(object, index)(object.as_raw(), &mut raw).unwrap();
        (!raw.is_null()).then(|| IInspectable::from_raw(raw))
    }
}

fn put(object: &IInspectable, index: usize, value: Option<&IInspectable>) {
    let raw = value.map_or(std::ptr::null_mut(), |value| value.as_raw());
    unsafe { method::<unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT>(object, index)(object.as_raw(), raw) }.unwrap();
}

/// A method that takes one argument and returns an object.
fn object_for(object: &IInspectable, index: usize, argument: *mut c_void) -> Option<IInspectable> {
    let mut raw = std::ptr::null_mut();
    unsafe {
        type Call = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
        method::<Call>(object, index)(object.as_raw(), argument, &mut raw).unwrap();
        (!raw.is_null()).then(|| IInspectable::from_raw(raw))
    }
}

fn text(text: &HSTRING) -> *mut c_void {
    unsafe { std::mem::transmute_copy(text) }
}

const UI_ELEMENT: u128 = 0x676d0be9_b65c_41c6_ba40_58cf87f201c1;
const FRAMEWORK_ELEMENT: u128 = 0xa391d09b_4a99_4b7c_9d8d_6fa5d01f6fbf;
const DEPENDENCY_OBJECT: u128 = 0x5c526665_f60e_4912_af59_5fe0680f089d;
const SHAPE: u128 = 0x786f2b75_9aa0_454d_ae06_a2466e37c832;
const BRUSH: u128 = 0x8806a321_1e06_422c_a1cc_01696559e021;
const BORDER: u128 = 0x797c4539_45bd_4633_a044_bfb02ef5170f;
const SOLID_COLOR_BRUSH: u128 = 0x9d850850_66f3_48df_9a8f_824bd5e070af;
const ACRYLIC_BRUSH: u128 = 0x79bbcf4e_cd66_4f1b_a8b6_cd6d2977c18d;
const COMPOSITION_BRUSH: u128 = 0x03e432d9_b35c_4a79_811c_c5652004da0e;

fn load(markup: &str) -> IInspectable {
    let reader = statics("Windows.UI.Xaml.Markup.XamlReader", 0x9891c6bd_534f_4955_b85a_8a8dc0dca602).unwrap();
    object_for(&reader, 0, text(&HSTRING::from(markup))).unwrap()
}

fn find(root: &IInspectable, name: &str) -> IInspectable {
    object_for(&interface(root, FRAMEWORK_ELEMENT), 45, text(&HSTRING::from(name))).unwrap_or_else(|| panic!("no {name}"))
}

// ---- the commands ----

fn color(color: [u8; 4]) -> String {
    let [a, r, g, b] = color;
    format!("#{a:02X}{r:02X}{g:02X}{b:02X}")
}

fn brush(shape: &IInspectable) -> String {
    let Some(brush) = object_at(shape, 0) else { return "none".into() };
    let has = |id| unsafe { brush.query(&GUID::from_u128(id), &mut std::ptr::null_mut()) }.is_ok();
    if has(ACRYLIC_BRUSH) {
        let acrylic = interface(&brush, ACRYLIC_BRUSH);
        format!(
            "acrylic:source={},tint={},opacity={:.3},fallback={}",
            value::<i32>(&acrylic, 0),
            color(value(&acrylic, 2)),
            value::<f64>(&acrylic, 4),
            color(value(&interface(&brush, COMPOSITION_BRUSH), 0))
        )
    } else if has(SOLID_COLOR_BRUSH) {
        color(value(&interface(&brush, SOLID_COLOR_BRUSH), 0))
    } else {
        brush.GetRuntimeClassName().unwrap().to_string_lossy()
    }
}

fn probe(name: &str, element: &IInspectable) -> String {
    let (ui, framework) = (interface(element, UI_ELEMENT), interface(element, FRAMEWORK_ELEMENT));
    format!("{name}=o:{:.2},v:{},w:{:.0}", value::<f64>(&ui, 3), value::<i32>(&ui, 15), value::<f64>(&framework, 9))
}

/// The corner radius of the template's part, -1 before the template was applied.
fn template_radius(templated: &IInspectable) -> f64 {
    let helper = statics("Windows.UI.Xaml.Media.VisualTreeHelper", 0xe75758c4_d25d_4b1d_971f_596f17f12baa).unwrap();
    let templated = interface(templated, DEPENDENCY_OBJECT);
    let mut raw = std::ptr::null_mut();
    unsafe {
        type GetChild = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut *mut c_void) -> HRESULT;
        let found = method::<GetChild>(&helper, 4)(helper.as_raw(), templated.as_raw(), 0, &mut raw);
        if found.is_err() || raw.is_null() {
            return -1.0;
        }
        value::<[f64; 4]>(&interface(&IInspectable::from_raw(raw), BORDER), 6)[0]
    }
}

impl Island {
    fn new(class: &str, markup: &str, top: i32, width: i32) -> windows_core::Result<Self> {
        unsafe {
            let module = GetModuleHandleW(None)?.into();
            let class = HSTRING::from(class);
            let class = windows::core::PCWSTR(class.as_ptr());
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module, lpszClassName: class, ..Default::default() });
            let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let window =
                CreateWindowExW(style, class, w!("Taskbar test"), WS_POPUP, -12_000, top, width, 48, None, None, Some(module), None)?;

            let factory = statics("Windows.UI.Xaml.Hosting.DesktopWindowXamlSource", 0x5cd61dc0_2561_56e1_8e75_6e44173805e3)?;
            let (mut inner, mut source) = (std::ptr::null_mut(), std::ptr::null_mut());
            type Create = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
            method::<Create>(&factory, 0)(factory.as_raw(), std::ptr::null_mut(), &mut inner, &mut source).ok()?;
            let source = IInspectable::from_raw(source);
            // IDesktopWindowXamlSourceNative, whose base is IUnknown: AttachToWindow and get_WindowHandle.
            let native = interface(&source, 0x3cbcf1bf_2f76_4e9c_96ab_e84b37972554);
            let table = *native.as_raw().cast::<*const *const c_void>();
            let attach: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT = std::mem::transmute(*table.add(3));
            let get_window: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT = std::mem::transmute(*table.add(4));
            attach(native.as_raw(), window).ok()?;
            let mut content = HWND::default();
            get_window(native.as_raw(), &mut content).ok()?;
            SetWindowPos(content, None, 0, 0, width, 48, SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOZORDER)?;

            let root = load(markup);
            put(&interface(&source, 0xd585bfe1_00ff_51be_ba1d_a1329956ea0a), 1, Some(&interface(&root, UI_ELEMENT)));
            let mut island =
                Self { window, content, _source: source, fill: root.clone(), stroke: root.clone(), root, detached: HashMap::new() };
            island.new_background();
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            Ok(island)
        }
    }

    /// Another background in place of the one there is, as when a taskbar is made again.
    fn new_background(&mut self) {
        let background = load(BACKGROUND);
        self.fill = interface(&find(&background, "BackgroundFill"), SHAPE);
        self.stroke = interface(&find(&background, "BackgroundStroke"), SHAPE);
        put(&interface(&find(&self.root, "BackgroundHost"), BORDER), 11, Some(&interface(&background, UI_ELEMENT)));
    }

    fn answer(&mut self, command: &str, rest: &[&str]) -> String {
        match (command, rest) {
            ("fill", []) => format!("fill={} stroke={}", brush(&self.fill), brush(&self.stroke)),
            ("probe", []) => format!(
                "{} {} templated=r:{:.0}",
                probe("inside", &self.inside()),
                probe("outside", &find(&self.root, "Outside")),
                template_radius(&find(&self.root, "Templated"))
            ),
            ("size", []) => {
                let root = interface(&self.root, FRAMEWORK_ELEMENT);
                format!("{:.0}x{:.0}", value::<f64>(&root, 7), value::<f64>(&root, 8))
            }
            // Puts another brush on the background, as Windows does when its theme changes.
            ("refill", [color]) => {
                let brush =
                    load(&format!("<SolidColorBrush xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Color='{color}' />"));
                put(&self.fill, 1, Some(&interface(&brush, BRUSH)));
                "refilled".into()
            }
            ("rebuild", []) => {
                self.new_background();
                "rebuilt".into()
            }
            // Takes what is in a Border out of the tree and puts the same objects back. XAML reports a branch that comes
            // back from the inside out.
            ("detach", [name]) => {
                let border = interface(&find(&self.root, name), BORDER);
                self.detached.insert((*name).into(), object_at(&border, 10).unwrap());
                put(&border, 11, None);
                "detached".into()
            }
            ("attach", [name]) => {
                let border = interface(&find(&self.root, name), BORDER);
                put(&border, 11, self.detached.remove(*name).as_ref());
                "attached".into()
            }
            ("resize", [width, height]) => {
                let (width, height) = (width.parse().unwrap(), height.parse().unwrap());
                for window in [self.window, self.content] {
                    unsafe { SetWindowPos(window, None, 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
                }
                "resized".into()
            }
            _ => panic!("unknown command {command}"),
        }
    }

    /// Also while its branch is out of the tree, where the root does not find it.
    fn inside(&self) -> IInspectable {
        find(self.detached.get("StyleHost").unwrap_or(&self.root), "Inside")
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == COMMAND {
        let line = COMMANDS.lock().unwrap().remove(0);
        let words: Vec<&str> = line.split_whitespace().collect();
        let answer = std::panic::catch_unwind(|| {
            let island: usize = words[1].parse().unwrap();
            ISLANDS.with_borrow_mut(|islands| islands[island - 1].answer(words[0], &words[2..]))
        });
        say(&answer.unwrap_or_else(|_| format!("failed: {line}")));
        return LRESULT(0);
    }
    if message == WM_CLOSE {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Answers `ready <process> <thread> <window 1> <window 2>`, or `unsupported <why>` where Windows cannot host XAML.
pub fn run() -> ! {
    match start() {
        Ok(ready) => say(&ready),
        Err(error) => {
            say(&format!("unsupported {error}"));
            std::process::exit(0);
        }
    }
    let window = ISLANDS.with_borrow(|islands| islands[0].window.0 as usize);
    std::thread::spawn(move || {
        let post = |message| unsafe { PostMessageW(Some(HWND(window as *mut _)), message, WPARAM(0), LPARAM(0)) }.unwrap();
        for line in std::io::stdin().lock().lines().map_while(Result::ok).take_while(|line| line != "quit") {
            COMMANDS.lock().unwrap().push(line);
            post(COMMAND);
        }
        post(WM_CLOSE);
    });
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    std::process::exit(0)
}

fn start() -> windows_core::Result<String> {
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }?;
    let manager = statics("Windows.UI.Xaml.Hosting.WindowsXamlManager", 0x28258a12_7d82_505b_b210_712b04a58882)?;
    let mut raw = std::ptr::null_mut();
    unsafe {
        // Kept for as long as the process runs.
        method::<unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT>(&manager, 0)(manager.as_raw(), &mut raw).ok()?;
    }
    let mut classes = CLASSES.split(',');
    let mut island = |name, top, width| Island::new(classes.next().unwrap_or_default(), &island_markup(name), top, width);
    let islands = vec![island("x:Name='TaskbarFrame'", -12_000, 1200)?, island("", -11_800, 800)?];
    let (first, second) = (islands[0].window.0 as isize, islands[1].window.0 as isize);
    ISLANDS.set(islands);
    Ok(format!("ready {} {} {first} {second}", std::process::id(), unsafe { GetCurrentThreadId() }))
}

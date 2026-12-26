//! The whole service on a desktop nobody sees, with a stand-in for File Explorer.
//!
//! Nothing here touches the desktop in use: windows belong to the desktop their thread is on, and every thread is put on
//! the hidden one first. Where Windows doesn't allow such a desktop, these tests say so and check nothing.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GENERIC_ALL, HWND, LPARAM, LRESULT, POINTL, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IDataObject,
};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, GetThreadDesktop, HDESK, SetThreadDesktop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationSelectionItemPattern,
    TreeScope_Descendants, UIA_ExpandCollapsePatternId, UIA_SelectionItemPatternId,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_RETURN, VK_RIGHT, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GWLP_USERDATA,
    GetMessageW, GetWindow, GetWindowLongPtrW, HWND_TOP, HWND_TOPMOST, IsWindow, IsWindowVisible, MSG, PM_NOREMOVE, PM_QS_SENDMESSAGE,
    PeekMessageW, PostMessageW, RegisterClassExW, SW_MAXIMIZE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetParent,
    SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NULL, WNDCLASSEXW, WS_CHILD, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
    WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::desk::instance;
use crate::items::tests::Folder;
use crate::layout::{Display, Pixels};
use crate::look::DesktopLook;
use crate::model::{DesktopGroup, DesktopSettings, DesktopWidgetKind, tests::group};
use crate::player::{Media, tests::make_video};
use crate::screen::{self, class_name, text, window_rect};
use crate::service::{DesktopCallbacks, DesktopService, Readings, Stage};
use crate::wallpaper::WallpaperStatus;

/// Desktops share a small pool of memory, so there is one at a time.
static ONE: Mutex<()> = Mutex::new(());

struct Hidden {
    desktop: HDESK,
    before: HDESK,
    explorer: Option<Explorer>,
    _one: MutexGuard<'static, ()>,
}

impl Hidden {
    /// Moves this test to a desktop of its own.
    fn new(kind: Kind) -> Option<Self> {
        let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let before = GetThreadDesktop(GetCurrentThreadId()).ok()?;
            let name = text(&format!("SoltexTests-{}", std::process::id()));
            let made = CreateDesktopW(PCWSTR(name.as_ptr()), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None);
            let Some(desktop) = made.ok().filter(|desktop| SetThreadDesktop(*desktop).is_ok()) else {
                eprintln!("skipped: no hidden desktop here");
                return None;
            };
            let mut hidden = Self { desktop, before, explorer: None, _one: one };
            hidden.explorer = Some(Explorer::start(hidden.desktop, kind));
            Some(hidden)
        }
    }

    fn start(&self, settings: DesktopSettings) -> Running {
        let desktop = self.desktop.0 as isize;
        let (edited, edits) = mpsc::channel();
        let edited = Mutex::new(edited);
        let opened = Arc::new(Mutex::new(Vec::new()));
        *OPENED.lock().unwrap_or_else(PoisonError::into_inner) = opened.clone();
        let stage = Stage {
            enter: Arc::new(move || unsafe { SetThreadDesktop(HDESK(desktop as *mut _)) }.expect("the hidden desktop")),
            settle: Duration::from_millis(100),
            open: |path, folder| {
                let opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner).clone();
                opened.lock().unwrap().push((path.to_owned(), folder));
            },
            power: false,
            reads: Arc::default(),
        };
        let reads = stage.reads.clone();
        let callbacks = DesktopCallbacks {
            changed: Arc::new(|| {}),
            edited: Arc::new(move |settings| {
                let _ = edited.lock().unwrap().send(settings);
            }),
            readings: Arc::new(|| Readings { cpu_percent: Some(12.0), memory_percent: Some(64.0), ..Default::default() }),
        };
        Running { service: Some(DesktopService::on_stage(settings, DesktopLook::default(), callbacks, stage)), edits, reads, opened }
    }
}

type Opened = Arc<Mutex<Vec<(String, bool)>>>;
static OPENED: std::sync::LazyLock<Mutex<Opened>> = std::sync::LazyLock::new(Mutex::default);

impl Drop for Hidden {
    fn drop(&mut self) {
        self.explorer = None;
        unsafe {
            let _ = SetThreadDesktop(self.before);
            let _ = CloseDesktop(self.desktop);
        }
    }
}

struct Running {
    service: Option<DesktopService>,
    edits: Receiver<DesktopSettings>,
    reads: Arc<AtomicU32>,
    opened: Opened,
}

impl Running {
    fn service(&self) -> &DesktopService {
        self.service.as_ref().unwrap()
    }

    /// What the app is given to save next.
    fn edit(&self) -> DesktopSettings {
        self.edits.recv_timeout(Duration::from_secs(20)).expect("a change")
    }

    fn stop(&mut self) {
        self.service = None;
    }
}

/// How the stand-in shows its icons.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// The desktop window draws the wallpaper itself, icons float above.
    Raised,
    /// The icons move to a window of their own when asked.
    Split,
}

const LEAVE: u32 = WM_APP + 100;

/// The windows File Explorer has on the desktop, without File Explorer.
struct Explorer {
    desktop: HWND,
    thread: Option<JoinHandle<()>>,
}

unsafe extern "system" fn plain(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == 0x052C && unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } == 1 {
        unsafe {
            let make = || {
                CreateWindowExW(WINDOW_EX_STYLE(0), w!("WorkerW"), w!(""), WS_POPUP | WS_VISIBLE, 0, 0, 800, 600, None, None, None, None)
                    .unwrap()
            };
            if FindWindowExW(None, None, w!("WorkerW"), None).is_err() {
                // The one with the icons is above the one with the wallpaper.
                let (_wallpaper, holder) = (make(), make());
                let icons = FindWindowExW(Some(window), None, w!("SHELLDLL_DefView"), None).unwrap();
                let _ = SetParent(icons, Some(holder));
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn class(name: PCWSTR) {
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(plain),
        hInstance: instance(),
        lpszClassName: name,
        ..Default::default()
    };
    // Fails when it is there already.
    unsafe { RegisterClassExW(&class) };
}

impl Explorer {
    fn start(desktop: HDESK, kind: Kind) -> Self {
        let desktop = desktop.0 as isize;
        let (send, receive) = mpsc::channel();
        let thread = std::thread::spawn(move || unsafe {
            SetThreadDesktop(HDESK(desktop as *mut _)).unwrap();
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            [w!("Progman"), w!("SHELLDLL_DefView"), w!("WorkerW")].into_iter().for_each(class);
            let extra = if kind == Kind::Raised { WS_EX_NOREDIRECTIONBITMAP } else { WINDOW_EX_STYLE(0) };
            let (progman, style) = (w!("Progman"), WS_POPUP | WS_VISIBLE);
            let main = CreateWindowExW(extra, progman, w!(""), style, 0, 0, 1920, 1080, None, None, Some(instance()), None).unwrap();
            let (view, style) = (w!("SHELLDLL_DefView"), WS_CHILD | WS_VISIBLE);
            let icons =
                CreateWindowExW(WINDOW_EX_STYLE(0), view, w!(""), style, 0, 0, 1920, 1080, Some(main), None, Some(instance()), None);
            icons.unwrap();
            if kind == Kind::Split {
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(main, GWLP_USERDATA, 1);
            }
            send.send(main.0 as isize).unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).0 > 0 && message.message != LEAVE {
                DispatchMessageW(&message);
            }
            for class in [w!("Progman"), w!("WorkerW"), w!("WorkerW")] {
                if let Ok(window) = FindWindowExW(None, None, class, None) {
                    let _ = DestroyWindow(window);
                }
            }
        });
        Self { desktop: HWND(receive.recv().unwrap() as *mut _), thread: Some(thread) }
    }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        let _ = unsafe { PostMessageW(Some(self.desktop), LEAVE, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What Explorer tells every window as it starts.
fn explorer_started() {
    let message = unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(w!("TaskbarCreated")) };
    for window in [named("Soltex.Desktop.Events"), named("Soltex.Desktop.VideoEvents")].concat() {
        unsafe { SendMessageW(window, message, None, None) };
    }
}

fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// The windows on this desktop, the topmost first.
fn windows() -> Vec<HWND> {
    unsafe extern "system" fn add(window: HWND, found: LPARAM) -> BOOL {
        unsafe { &mut *(found.0 as *mut Vec<HWND>) }.push(window);
        true.into()
    }
    let mut found: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(add), LPARAM(&raw mut found as isize)) };
    found
}

fn named(class: &str) -> Vec<HWND> {
    windows().into_iter().filter(|window| class_name(*window) == class).collect()
}

fn boxes() -> Vec<HWND> {
    named("Soltex.Desktop.Box").into_iter().filter(|window| unsafe { IsWindowVisible(*window) }.as_bool()).collect()
}

/// The box with this name.
fn titled(name: &str) -> HWND {
    let title = |window: HWND| {
        let mut buffer = [0_u16; 200];
        let length = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(window, &mut buffer) };
        soltex_win::from_wide(&buffer[..length.max(0) as usize])
    };
    until(name, || boxes().into_iter().any(|window| title(window) == name));
    boxes().into_iter().find(|window| title(*window) == name).unwrap()
}

fn rect(window: HWND) -> Pixels {
    window_rect(window).expect("a window")
}

fn owner(window: HWND) -> Option<HWND> {
    unsafe { GetWindow(window, GW_OWNER) }.ok()
}

fn main_display() -> Display {
    screen::displays().into_iter().find(|display| display.primary).unwrap()
}

/// A mouse message at a point of the box, in device-independent pixels.
fn mouse(window: HWND, message: u32, x: f64, y: f64) {
    let scale = main_display().scale;
    let (x, y) = ((x * scale).round() as i32, (y * scale).round() as i32);
    let point = LPARAM(((y as u16 as u32) << 16 | x as u16 as u32) as isize);
    unsafe { PostMessageW(Some(window), message, WPARAM(0), point) }.unwrap();
}

fn press(window: HWND, key: VIRTUAL_KEY) {
    unsafe { PostMessageW(Some(window), WM_KEYDOWN, WPARAM(key.0.into()), LPARAM(0)) }.unwrap();
}

/// Waits until the window has dealt with everything sent to it so far.
fn settle(window: HWND) {
    unsafe { SendMessageW(window, WM_NULL, None, None) };
}

/// A group on the main display, away from every edge things line up with.
fn placed(id: &str, left: f64) -> DesktopGroup {
    let display = main_display();
    let work = |pixels: i32| f64::from(pixels) / display.scale;
    DesktopGroup {
        title: id.to_uppercase(),
        left: work(display.work.left) + left,
        top: work(display.work.top) + 100.0,
        scale: Some(display.scale),
        ..group(id)
    }
}

fn with(groups: Vec<DesktopGroup>) -> DesktopSettings {
    DesktopSettings { groups: crate::model::DesktopGroups(groups), ..Default::default() }
}

/// An ordinary window of some app.
fn app(style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE) -> HWND {
    class(w!("SoltexTests.App"));
    unsafe {
        let made = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SoltexTests.App"), w!(""), style, 60, 60, 400, 300, None, None, None, None);
        let window = made.unwrap();
        let _ = ShowWindow(window, SW_SHOWNA);
        window
    }
}

#[test]
fn boxes_stay_right_above_the_desktop() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let desktop = hidden.explorer.as_ref().unwrap().desktop;
    let app = app(WS_OVERLAPPEDWINDOW);
    let settings = with(vec![placed("a", 60.0), placed("b", 400.0)]).with_widget(DesktopWidgetKind::Clock);
    let mut running = hidden.start(settings);
    until("three boxes", || boxes().len() == 3);
    let _ = (titled("Desktop group A"), titled("Desktop group B"), titled("Clock widget"));

    let order = || windows().into_iter().filter(|w| *w == app || *w == desktop || boxes().contains(w)).collect::<Vec<_>>();
    let right = |order: &[HWND]| order.len() == 5 && order[0] == app && order[4] == desktop;
    assert!(boxes().iter().all(|window| owner(*window) == Some(desktop)));
    until("the app in front", || right(&order()));
    // Whoever raises one, it stays down.
    let front = boxes()[0];
    unsafe { SetWindowPos(front, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
    assert!(right(&order()));
    // Showing the desktop brings its window to the front: the boxes come along.
    unsafe { SetWindowPos(desktop, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
    let place = |window| windows().iter().position(|other| *other == window).unwrap();
    assert!(boxes().iter().all(|window| place(*window) < place(desktop)));
    // Also under an always-on-top window, without becoming one.
    unsafe { SetWindowPos(app, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
    unsafe { SetWindowPos(front, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
    let topmost = |window| unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
    assert!(topmost(app) && !boxes().into_iter().any(topmost));
    assert!(boxes().iter().all(|window| place(app) < place(*window) && place(*window) < place(desktop)));
    // Nor does Alt+F4 close one.
    unsafe { PostMessageW(Some(front), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    settle(front);
    assert_eq!(boxes().len(), 3);

    running.stop();
    assert!(boxes().is_empty() && named("Soltex.Desktop.Events").is_empty());
    let _ = unsafe { DestroyWindow(app) };
}

#[test]
fn a_box_is_where_its_settings_say() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let scale = main_display().scale;
    let one = placed("a", 60.0);
    let mut running = hidden.start(with(vec![one.clone()]));
    let window = titled("Desktop group A");
    let pixels = |dip: f64| (dip * scale).round() as i32;
    let expected = Pixels::new(pixels(one.left), pixels(one.top), pixels(280.0), pixels(220.0));
    until("its place", || rect(window) == expected);

    // Another place, size, title and folder: the same window.
    let folder = Folder::new();
    folder.file("one.txt");
    let other = DesktopGroup { left: one.left + 40.0, width: 400.0, title: "Other".into(), folder: Some(folder.text()), ..one.clone() };
    running.service().apply(with(vec![other]));
    let moved = Pixels::new(pixels(one.left + 40.0), expected.top, pixels(400.0), expected.height());
    until("the new place", || rect(window) == moved);
    assert_eq!(titled("Desktop group Other"), window);

    // Its folder goes away, which is said, and the group stays.
    until("the folder is read", || running.reads.load(Ordering::Relaxed) >= 2);
    let missing = DesktopGroup { folder: Some(folder.0.join("gone").to_string_lossy().into_owned()), ..one };
    running.service().apply(with(vec![missing]));
    until("a problem", || !running.service().snapshot().groups.is_empty());
    let status = running.service().snapshot();
    assert_eq!(status.group_problem("a"), Some("This folder can't be found."));
    assert_eq!(status.problems(), ["A: This folder can't be found."]);
    assert_eq!(boxes(), [window]);

    // Without groups there is no window and no thread.
    running.service().apply(DesktopSettings::default());
    until("no windows", || boxes().is_empty());
    until("no threads", || running.service().idle());
    assert!(running.service().snapshot().problems().is_empty());
    running.service().apply(with(vec![placed("c", 60.0)]));
    let _ = titled("Desktop group C");
    running.stop();
    assert!(running.edits.try_recv().is_err(), "nobody changed anything on the desktop");
}

#[test]
fn nothing_runs_while_nothing_is_on() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let mut running = hidden.start(DesktopSettings::default().with_arrange(true));
    assert!(running.service().idle());
    running.service().set_look(DesktopLook { opacity: 100, ..Default::default() });
    running.service().try_again();
    assert!(running.service().idle() && named("Soltex.Desktop.Events").is_empty());
    running.stop();
}

#[test]
fn a_click_on_the_header_rolls_a_group_up() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let mut running = hidden.start(with(vec![placed("a", 60.0)]));
    let window = titled("Desktop group A");
    let height = |dip: f64| (dip * main_display().scale).round() as i32;
    let click = |message| {
        mouse(window, message, 90.0, 15.0);
        mouse(window, WM_LBUTTONUP, 90.0, 15.0);
    };
    click(WM_LBUTTONDOWN);
    assert!(running.edit().groups[0].rolled_up);
    until("rolled up", || rect(window).height() == height(34.0));
    // A double click is two clicks for Windows, and one for the group.
    click(WM_LBUTTONDOWN);
    click(WM_LBUTTONDBLCLK);
    let saved = running.edit();
    assert!(!saved.groups[0].rolled_up && saved.groups[0].height == 220.0);
    until("rolled down", || rect(window).height() == height(220.0));
    settle(window);
    assert!(running.edits.try_recv().is_err());

    // Pressed on the header, let go elsewhere: nothing. And without arranging, dragging doesn't move it.
    let before = rect(window);
    mouse(window, WM_LBUTTONDOWN, 90.0, 15.0);
    mouse(window, WM_MOUSEMOVE, 120.0, 90.0);
    mouse(window, WM_LBUTTONUP, 120.0, 90.0);
    settle(window);
    assert_eq!(rect(window), before);
    running.stop();
    assert!(running.edits.try_recv().is_err());
}

#[test]
fn arranging_moves_and_resizes() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let scale = main_display().scale;
    let one = placed("a", 60.0);
    let mut running = hidden.start(with(vec![one.clone()]).with_arrange(true));
    let window = titled("Desktop group A");
    let start = rect(window);
    let pixels = |dip: f64| (dip * scale).round() as i32;

    mouse(window, WM_LBUTTONDOWN, 90.0, 15.0);
    mouse(window, WM_MOUSEMOVE, 90.0 + 50.0, 15.0 + 40.0);
    mouse(window, WM_LBUTTONUP, 90.0, 15.0);
    let saved = running.edit().groups[0].clone();
    let moved = rect(window);
    // Where a pixel falls depends on the scale.
    let near = |a: i32, b: i32| (a - b).abs() <= 1;
    assert!(near(moved.left, start.left + pixels(50.0)) && near(moved.top, start.top + pixels(40.0)), "{start:?} {moved:?}");
    assert_eq!((moved.width(), moved.height()), (start.width(), start.height()));
    assert_eq!((pixels(saved.left), pixels(saved.top), saved.scale), (moved.left, moved.top, Some(scale)));
    assert_eq!(saved.title, "A");

    // The corner, further than a group can shrink.
    mouse(window, WM_LBUTTONDOWN, 277.0, 217.0);
    mouse(window, WM_MOUSEMOVE, 10.0, 10.0);
    mouse(window, WM_LBUTTONUP, 10.0, 10.0);
    let saved = running.edit().groups[0].clone();
    assert!((saved.width - 180.0).abs() < 1.0 && (saved.height - 120.0).abs() < 1.0, "{saved:?}");
    until("small", || rect(window).width() == pixels(180.0));

    // Escape puts it back, and nothing is saved.
    let before = rect(window);
    mouse(window, WM_LBUTTONDOWN, 90.0, 15.0);
    mouse(window, WM_MOUSEMOVE, 150.0, 115.0);
    until("moving", || rect(window) != before);
    press(window, VK_ESCAPE);
    until("back", || rect(window) == before);
    mouse(window, WM_LBUTTONUP, 150.0, 115.0);
    settle(window);
    assert!(running.edits.try_recv().is_err());

    // The arrow keys.
    let earlier = running.service().snapshot().settings;
    press(window, VK_RIGHT);
    let saved = running.edit().groups[0].clone();
    assert!(near(pixels(saved.left), before.left + pixels(8.0)));
    until("nudged", || near(rect(window).left, before.left + pixels(8.0)));
    // The app could not save that and gives the settings as they were.
    running.service().apply(earlier);
    until("back again", || rect(window) == before);
    running.stop();
}

#[test]
fn the_keyboard_opens_and_removes_items() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let folder = Folder::new();
    let files: Vec<String> = ["a.txt", "b.txt", "c.txt", "d.txt"].iter().map(|name| folder.file(name)).collect();
    let one = DesktopGroup { items: files.clone(), ..placed("a", 60.0) };
    let mut running = hidden.start(with(vec![one, DesktopGroup { folder: Some(folder.text()), ..placed("b", 400.0) }]));
    let (list, view) = (titled("Desktop group A"), titled("Desktop group B"));
    until("both are read", || running.service().shown() == [4, 4]);

    let opened = || running.opened.lock().unwrap().clone();
    press(list, VK_DOWN);
    press(list, VK_RIGHT);
    press(list, VK_RETURN);
    until("the second item opens", || opened() == [(files[1].clone(), false)]);
    // Gone from the list; the file stays.
    press(list, VK_DELETE);
    assert_eq!(running.edit().groups[0].items, [files[0].clone(), files[2].clone(), files[3].clone()]);
    assert!(std::path::Path::new(&files[1]).exists());

    // From a folder, Delete takes nothing away.
    press(view, VK_END);
    press(view, VK_DELETE);
    press(view, VK_RETURN);
    until("the last item opens", || opened().len() == 2);
    assert!(opened()[1].0.ends_with("d.txt"));
    assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 4);
    // A double click opens too, a single one doesn't.
    mouse(view, WM_LBUTTONDOWN, 45.0, 60.0);
    mouse(view, WM_LBUTTONUP, 45.0, 60.0);
    settle(view);
    assert_eq!(opened().len(), 2);
    mouse(view, WM_LBUTTONDBLCLK, 45.0, 60.0);
    until("the first item opens", || opened().len() == 3);
    assert!(opened()[2].0.ends_with("a.txt"));
    press(view, VK_TAB);
    unsafe { PostMessageW(Some(view), WM_MOUSEWHEEL, WPARAM(0xFF88 << 16), LPARAM(0)) }.unwrap();
    settle(view);
    running.stop();
    assert!(running.edits.try_recv().is_err());
}

#[test]
fn folders_are_read_only_when_they_change() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let folder = Folder::new();
    folder.file("first.txt");
    let one = DesktopGroup { folder: Some(folder.text()), ..placed("a", 60.0) };
    let mut running = hidden.start(with(vec![one.clone()]));
    until("the first reading", || running.service().shown() == [1]);
    let reads = || running.reads.load(Ordering::Relaxed);
    assert_eq!(reads(), 1);

    // Moving, renaming and rolling don't read anything.
    running.service().apply(with(vec![DesktopGroup { left: one.left + 30.0, title: "New".into(), rolled_up: true, ..one.clone() }]));
    let window = titled("Desktop group New");
    running.service().apply(with(vec![DesktopGroup { title: "New".into(), ..one.clone() }]));
    until("rolled down", || rect(window).height() > 200);
    assert_eq!(reads(), 1);

    // Many files at once are a few readings.
    for index in 0..300 {
        folder.file(&format!("{index}.txt"));
    }
    until("the first two hundred", || running.service().shown() == [200]);
    std::thread::sleep(Duration::from_millis(2500));
    assert!((2..=6).contains(&reads()), "{} readings", reads());

    // A folder that comes back is found when asked.
    let late = folder.0.join("late");
    running.service().apply(with(vec![DesktopGroup { folder: Some(late.to_string_lossy().into_owned()), ..one }]));
    until("missing", || !running.service().snapshot().groups.is_empty());
    std::fs::create_dir(&late).unwrap();
    std::fs::write(late.join("x.txt"), "x").unwrap();
    running.service().try_again();
    until("found", || running.service().shown() == [1] && running.service().snapshot().groups.is_empty());
    running.stop();
}

#[test]
fn boxes_come_back_after_explorer_restarts() {
    let Some(mut hidden) = Hidden::new(Kind::Raised) else { return };
    let mut running = hidden.start(with(vec![placed("a", 60.0), placed("b", 400.0)]));
    until("two boxes", || boxes().len() == 2);
    let before = boxes();
    let places: Vec<Pixels> = before.iter().map(|window| rect(*window)).collect();
    // The boxes outlive their owner, as windows of another program, but belong to nobody.
    hidden.explorer = None;
    until("on their own", || boxes().iter().all(|window| owner(*window).is_none()));
    hidden.explorer = Some(Explorer::start(hidden.desktop, Kind::Raised));
    let desktop = hidden.explorer.as_ref().unwrap().desktop;
    let owned = || boxes().len() == 2 && boxes().iter().all(|window| owner(*window) == Some(desktop));
    explorer_started();
    until("owned by the new one", owned);
    // Told again with nothing changed, the boxes stay as they are.
    let now = boxes();
    explorer_started();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(boxes(), now);
    // One that Windows did take away comes back as well.
    let taken = now[0].0 as isize;
    running.service().on_desk(move || unsafe { DestroyWindow(HWND(taken as *mut _)) }.unwrap());
    until("taken", || !unsafe { IsWindow(Some(now[0])) }.as_bool());
    until("both again", owned);
    let mut now: Vec<Pixels> = boxes().iter().map(|window| rect(*window)).collect();
    assert!(now.len() == places.len() && now.drain(..).all(|place| places.contains(&place)));
    running.stop();
    assert!(boxes().is_empty() && running.edits.try_recv().is_err());
}

#[test]
fn a_drop_on_a_list_keeps_only_where_the_files_are() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let (folder, other) = (Folder::new(), Folder::new());
    let file = folder.file("a.txt");
    let view = DesktopGroup { folder: Some(other.text()), ..placed("b", 400.0) };
    let mut running = hidden.start(with(vec![placed("a", 60.0), view]));
    let (list, view) = (titled("Desktop group A"), titled("Desktop group B"));
    until("both are read", || running.service().shown() == [0, 0]);

    let id = |window| unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as usize;
    let any = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 | DROPEFFECT_MOVE.0);
    let (send, receive): (Sender<(DROPEFFECT, DROPEFFECT, DROPEFFECT)>, _) = mpsc::channel();
    let (path, list, view) = (file.clone(), (list.0 as isize, id(list)), (view.0 as isize, id(view)));
    running.service().on_desk(move || unsafe {
        let data: IDataObject = crate::drop::data(&path).unwrap();
        let target = |(window, id): (isize, usize)| crate::drop::target(HWND(window as *mut _), id);
        let (keys, at) = (MODIFIERKEYS_FLAGS(0), POINTL::default());
        let over = |on, allowed| {
            let (target, mut effect) = (target(on), allowed);
            target.DragEnter(&data, keys, at, &mut effect).unwrap();
            target.DragLeave().unwrap();
            effect
        };
        let (into_folder, only_moved) = (over(view, any), over(list, DROPEFFECT_MOVE));
        let (target, mut effect) = (target(list), any);
        target.DragEnter(&data, keys, at, &mut effect).unwrap();
        effect = any;
        target.Drop(&data, keys, at, &mut effect).unwrap();
        send.send((into_folder, only_moved, effect)).unwrap();
    });
    let (into_folder, only_moved, dropped) = receive.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(into_folder == DROPEFFECT_COPY || into_folder == DROPEFFECT_MOVE, "the folder decides as Explorer does: {into_folder:?}");
    assert_eq!(only_moved, DROPEFFECT_NONE);
    assert_eq!(dropped, DROPEFFECT_LINK);
    let items = running.edit().groups[0].items.clone();
    assert!(items.len() == 1 && crate::model::same_path(&items[0], &file));
    assert!(std::path::Path::new(&file).exists());
    until("it is shown", || running.service().shown() == [1, 0]);
    running.stop();
}

#[test]
fn a_screen_reader_can_use_a_group() {
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let folder = Folder::new();
    ["a.txt", "b.txt"].iter().for_each(|name| drop(folder.file(name)));
    let one = DesktopGroup { folder: Some(folder.text()), ..placed("a", 60.0) };
    let mut running = hidden.start(with(vec![one]).with_widget(DesktopWidgetKind::System));
    let (window, widget) = (titled("Desktop group A"), titled("System widget"));
    until("it is read", || running.service().shown() == [2]);
    let desktop = hidden.desktop.0 as isize;
    let (window, widget) = (window.0 as isize, widget.0 as isize);
    let names = std::thread::spawn(move || unsafe {
        SetThreadDesktop(HDESK(desktop as *mut _)).unwrap();
        CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
        let names = {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let within = |window: isize| -> Vec<(String, IUIAutomationElement)> {
                let root = automation.ElementFromHandle(HWND(window as *mut _)).unwrap();
                let all = root.FindAll(TreeScope_Descendants, &automation.CreateTrueCondition().unwrap()).unwrap();
                let found = (0..all.Length().unwrap()).map(|index| all.GetElement(index).unwrap());
                std::iter::once(root)
                    .chain(found)
                    .map(|element| (String::from_utf16_lossy(&element.CurrentName().unwrap()), element))
                    .collect()
            };
            let group = within(window);
            let names = |found: &[(String, IUIAutomationElement)]| found.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
            let names = (names(&group), names(&within(widget)));
            let (_, item) = group.iter().find(|(name, _)| name == "b.txt").unwrap();
            let item: IUIAutomationSelectionItemPattern = item.GetCurrentPatternAs(UIA_SelectionItemPatternId).unwrap();
            item.Select().unwrap();
            until("selected", || item.CurrentIsSelected().unwrap().as_bool());
            let (_, header) = group.iter().find(|(name, _)| name == "A").unwrap();
            let header: IUIAutomationExpandCollapsePattern = header.GetCurrentPatternAs(UIA_ExpandCollapsePatternId).unwrap();
            header.Collapse().unwrap();
            names
        };
        CoUninitialize();
        names
    });
    let (group, widget) = names.join().unwrap();
    assert_eq!(group, ["Desktop group A", "A", "Items", "a.txt", "b.txt"]);
    assert_eq!(widget, ["System widget", "CPU 12%", "Memory 64%"]);
    assert!(running.edit().groups[0].rolled_up);
    running.stop();
}

/// A video to play, or `None` where Windows can't make one.
fn video(folder: &Folder) -> Option<String> {
    let path = folder.0.join("test.mp4");
    let made = {
        let _media = Media::new()?;
        make_video(&path)
    };
    if let Err(error) = made {
        eprintln!("skipped: no video could be made here ({error})");
        return None;
    }
    Some(path.to_string_lossy().into_owned())
}

/// The windows with the video, in whichever window they are.
fn screens(parent: HWND) -> Vec<HWND> {
    let mut last = None;
    std::iter::from_fn(|| {
        last = unsafe { FindWindowExW(Some(parent), last, w!("Soltex.Desktop.Video"), None) }.ok();
        last
    })
    .collect()
}

#[test]
fn a_video_plays_under_the_icons_and_rests_behind_windows() {
    let folder = Folder::new();
    let Some(hidden) = Hidden::new(Kind::Raised) else { return };
    let Some(video) = video(&folder) else { return };
    let desktop = hidden.explorer.as_ref().unwrap().desktop;
    let mut running = hidden.start(DesktopSettings::default().with_wallpaper(Some(&video)));
    let status = || running.service().snapshot().wallpaper;
    until("the video is decided on", || !matches!(status(), WallpaperStatus::Off | WallpaperStatus::Starting));
    assert_eq!(status(), WallpaperStatus::Playing);

    let shown = screens(desktop);
    let displays = screen::displays();
    assert_eq!(shown.len(), displays.len(), "one for each display");
    for display in &displays {
        assert!(shown.iter().any(|window| rect(*window) == display.bounds), "{display:?}");
    }
    let style = |window| unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
    assert!(shown.iter().all(|window| style(*window) & WS_EX_LAYERED.0 != 0), "clicks go through to the desktop");
    // Under the icons: they come first among the children.
    let icons = unsafe { FindWindowExW(Some(desktop), None, w!("SHELLDLL_DefView"), None) }.unwrap();
    let below = |window| unsafe { GetWindow(window, windows::Win32::UI::WindowsAndMessaging::GW_HWNDNEXT) }.ok();
    assert!(below(icons).is_some_and(|window| shown.contains(&window)));

    let paused = || running.service().snapshot().wallpaper_paused;
    until("nothing in front", || !paused());
    let app = app(WS_OVERLAPPEDWINDOW);
    let _ = unsafe { ShowWindow(app, SW_MAXIMIZE) };
    until("it rests", paused);
    let _ = unsafe { DestroyWindow(app) };
    until("it goes on", || !paused());

    running.service().apply(DesktopSettings::default());
    until("gone", || screens(desktop).is_empty() && status() == WallpaperStatus::Off);
    until("no thread", || running.service().idle());
    running.stop();
}

#[test]
fn a_video_finds_the_older_desktop_and_a_new_explorer() {
    let folder = Folder::new();
    let Some(mut hidden) = Hidden::new(Kind::Split) else { return };
    let Some(video) = video(&folder) else { return };
    let mut running = hidden.start(DesktopSettings::default().with_wallpaper(Some(&video)));
    let status = || running.service().snapshot().wallpaper;
    let anywhere = || named("WorkerW").into_iter().flat_map(screens).count();
    let count = screen::displays().len();
    until("it plays", || status() == WallpaperStatus::Playing);
    assert_eq!(anywhere(), count);
    let holder = named("WorkerW")[0];
    assert!(unsafe { FindWindowExW(Some(holder), None, w!("SHELLDLL_DefView"), None) }.is_ok() && screens(holder).is_empty());

    hidden.explorer = None;
    until("gone with Explorer", || anywhere() == 0);
    hidden.explorer = Some(Explorer::start(hidden.desktop, Kind::Raised));
    let desktop = hidden.explorer.as_ref().unwrap().desktop;
    until("back in the new one", || screens(desktop).len() == count && status() == WallpaperStatus::Playing);
    running.stop();
    assert!(screens(desktop).is_empty() && named("Soltex.Desktop.VideoEvents").is_empty());
}

#[test]
fn nothing_windows_says_is_lost_while_busy() {
    let folder = Folder::new();
    let Some(mut hidden) = Hidden::new(Kind::Raised) else { return };
    let Some(video) = video(&folder) else { return };
    let mut running = hidden.start(with(vec![placed("a", 60.0)]).with_wallpaper(Some(&video)));
    let status = || running.service().snapshot().wallpaper;
    until("both are there", || boxes().len() == 1 && status() == WallpaperStatus::Playing);

    // Both threads in the middle of something that lets messages from other programs in, as drawing does.
    let hold = || {
        let (entered, over) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (inside, end) = (entered.clone(), over.clone());
        running.service().while_busy(move || {
            inside.fetch_add(1, Ordering::SeqCst);
            let start = Instant::now();
            while !end.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(20) {
                let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE) };
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        until("both are busy", || entered.load(Ordering::SeqCst) == 2);
        over
    };
    let over = hold();
    hidden.explorer = None;
    over.store(true, Ordering::SeqCst);
    until("the video is taken down", || status() == WallpaperStatus::NoDesktop);

    let over = hold();
    hidden.explorer = Some(Explorer::start(hidden.desktop, Kind::Raised));
    explorer_started();
    over.store(true, Ordering::SeqCst);
    let desktop = hidden.explorer.as_ref().unwrap().desktop;
    until("the box has its owner", || boxes().len() == 1 && owner(boxes()[0]) == Some(desktop));
    until("the video is back", || status() == WallpaperStatus::Playing && !screens(desktop).is_empty());
    running.stop();
}

/// A second of silence.
fn sound(folder: &Folder) -> String {
    let (rate, length) = (8000_u32, 8000_u32);
    let mut file = b"RIFF".to_vec();
    file.extend((36 + length).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16_u32.to_le_bytes());
    [1_u16, 1].iter().for_each(|part| file.extend(part.to_le_bytes()));
    [rate, rate].iter().for_each(|part| file.extend(part.to_le_bytes()));
    [1_u16, 8].iter().for_each(|part| file.extend(part.to_le_bytes()));
    file.extend(b"data");
    file.extend(length.to_le_bytes());
    file.extend(std::iter::repeat_n(128_u8, length as usize));
    let path = folder.0.join("sound.wav");
    std::fs::write(&path, file).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn what_cannot_be_shown_leaves_the_desktop_as_it_was() {
    let folder = Folder::new();
    let Some(mut hidden) = Hidden::new(Kind::Raised) else { return };
    let desktop = hidden.explorer.as_ref().unwrap().desktop;
    let missing = folder.0.join("later.mp4").to_string_lossy().into_owned();
    let wanted = |video: &str| DesktopSettings::default().with_wallpaper(Some(video));
    let mut running = hidden.start(wanted(&missing));
    let status = || running.service().snapshot().wallpaper;
    until("missing", || status() == WallpaperStatus::FileMissing);
    assert_eq!(running.service().snapshot().problems(), ["The wallpaper video was not found."]);

    running.service().apply(wanted(&folder.file("words.mp4")));
    until("not a video", || status() == WallpaperStatus::CannotPlay);
    running.service().apply(wanted(&sound(&folder)));
    until("asked again", || running.service().snapshot().settings.wallpaper.0.as_deref().is_some_and(|video| video.ends_with("wav")));
    std::thread::sleep(Duration::from_millis(500));
    until("only sound", || status() == WallpaperStatus::CannotPlay);
    assert!(screens(desktop).is_empty());

    let Some(video) = video(&folder) else { return };
    // The file is there now.
    running.service().apply(wanted(&missing));
    until("still missing", || status() == WallpaperStatus::FileMissing);
    std::fs::rename(&video, &missing).unwrap();
    running.service().try_again();
    until("it plays", || status() == WallpaperStatus::Playing);

    // No desktop window at all.
    hidden.explorer = None;
    until("nowhere to go", || status() == WallpaperStatus::NoDesktop);
    hidden.explorer = Some(Explorer::start(hidden.desktop, Kind::Raised));
    running.service().try_again();
    until("it plays again", || status() == WallpaperStatus::Playing);
    running.stop();
}

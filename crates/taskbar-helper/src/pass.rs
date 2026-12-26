//! The work on XAML threads: a pass shows the look on the background rectangles and applies the rules.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, EnumWindows, FindWindowExW, GA_ROOT, GWLP_HINSTANCE, GWLP_USERDATA, GetAncestor, GetClassNameW,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_MESSAGE, KillTimer, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    RegisterClassW, SetTimer, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NCDESTROY, WM_TIMER, WNDCLASSW,
};
use windows::core::{BOOL, PCWSTR, w};
use windows_core::{IInspectable, Interface};

use crate::abi::{Handle, IDesktopWindowXamlSourceNative, IFrameworkElement, IXamlDiagnostics};
use crate::book::{Added, Book, Place, TargetWork};
use crate::change::{self, Change, Result, code};
use crate::config::{self, Config};
use crate::guard::guarded;
use crate::log::log;
use crate::settings::{self, Kind, Look, Owner, TaskbarLooks};
use crate::{attach, com, worker};

/// The same in every build of the helper, so that each finds the others' windows ([`others_here`]).
const CLASS: PCWSTR = w!("SoltexTaskbarHelper2");
const APPLY: u32 = WM_APP + 0x51;
/// Sent: undo every rule's change on this thread.
pub const UNDO_STYLES: u32 = WM_APP + 0x52;

const RETRY_TIMER: usize = 1;
const RETRY_MILLISECONDS: u32 = 250;
const MOST_RETRIES: isize = 8;
const LEFT_TIMER: usize = 2;
const LEFT_MILLISECONDS: u32 = 500;
/// More threads with XAML than Explorer has.
const MOST_THREADS: usize = 8;
const MOST_TASKBAR_WINDOWS: usize = 16;

pub struct State {
    pub book: Book<Change>,
    /// The XAML threads with something to do, and the window on each that takes the messages for it.
    threads: Vec<(u32, isize)>,
    /// An app that has ended. The look rests as long as the settings name it.
    pub gone: Option<Owner>,
    /// The number of the change whose rules are in place.
    pub request: u32,
}

static STATE: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new(State { book: Book::new(), threads: Vec::new(), gone: None, request: 0 }));

/// Never held during a XAML call, nor while a [`Change`] is dropped.
pub fn lock() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn this_thread() -> u32 {
    unsafe { GetCurrentThreadId() }
}

// ---- reports of XAML, on the element's thread ----

pub fn element_added(added: &Added) {
    let work = lock().book.add(added);
    if work {
        thread_window(added.thread);
        worker::wake();
    }
}

pub fn element_removed(handle: Handle) {
    let unused = lock().book.remove(handle, this_thread());
    drop(unused);
    undo_left_later();
}

/// Undoes the changes of elements that left the tree, unless they come back within a moment, as when they only move.
fn undo_left_later() {
    let thread = this_thread();
    let window = {
        let state = lock();
        if !state.book.has_left(thread) {
            return;
        }
        state.threads.iter().find(|(id, _)| *id == thread).map(|(_, window)| *window)
    };
    if let Some(window) = window {
        unsafe { SetTimer(Some(HWND(window as *mut _)), LEFT_TIMER, LEFT_MILLISECONDS, None) };
    }
}

// ---- the thread's window ----

/// The window for this thread, made on first use.
fn thread_window(thread: u32) -> Option<isize> {
    let (known, full) = {
        let state = lock();
        (state.threads.iter().find(|(id, _)| *id == thread).map(|(_, window)| *window), state.threads.len() == MOST_THREADS)
    };
    if known.is_some() || full {
        return known;
    }
    let window = unsafe {
        let module = attach::module().into();
        // Fails once it is registered, which does not matter.
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module, lpszClassName: CLASS, ..Default::default() });
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(module), None)
    };
    match window {
        Ok(window) => {
            let window = window.0 as isize;
            lock().threads.push((thread, window));
            log!("XAML thread {thread} ready");
            Some(window)
        }
        Err(error) => {
            log!("the window for XAML thread {thread} failed: {error}");
            None
        }
    }
}

pub fn windows() -> Vec<isize> {
    lock().threads.iter().map(|(_, window)| *window).collect()
}

fn post(window: isize, message: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(window as *mut _)), message, WPARAM(0), LPARAM(0));
    }
}

/// Starts a pass on every XAML thread; without any yet, reports that nothing was found.
pub fn start_everywhere() {
    let windows = windows();
    for window in &windows {
        post(*window, APPLY);
    }
    if windows.is_empty() {
        let (look, resting) = look_now();
        report(look.kind, lock_request(), resting);
    }
}

fn lock_request() -> u32 {
    lock().request
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ours = guarded(true, || match message {
        APPLY => {
            // Several may have queued up; one pass covers them.
            let mut queued = MSG::default();
            while unsafe { PeekMessageW(&mut queued, Some(window), APPLY, APPLY, PM_REMOVE) }.as_bool() {}
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
            pass(window);
            true
        }
        WM_TIMER if wparam.0 == RETRY_TIMER => {
            unsafe {
                let _ = KillTimer(Some(window), RETRY_TIMER);
            }
            pass(window);
            true
        }
        WM_TIMER if wparam.0 == LEFT_TIMER => {
            unsafe {
                let _ = KillTimer(Some(window), LEFT_TIMER);
            }
            let changes = lock().book.take_left(this_thread());
            undo(changes);
            true
        }
        UNDO_STYLES => {
            let changes = lock().book.take_styles(this_thread());
            undo(changes);
            true
        }
        WM_NCDESTROY => {
            // The thread is ending, and its XAML with it: what is held of it is left alone.
            let thread = this_thread();
            let unused = {
                let mut state = lock();
                state.threads.retain(|(id, _)| *id != thread);
                state.book.forget_thread(thread)
            };
            std::mem::forget(unused);
            false
        }
        _ => false,
    });
    if ours { LRESULT(0) } else { unsafe { DefWindowProcW(window, message, wparam, lparam) } }
}

/// A pass, and a few more when a taskbar was not laid out yet (a display was just added). The window counts them.
fn pass(window: HWND) {
    let not_laid_out = apply();
    unsafe {
        let retries = GetWindowLongPtrW(window, GWLP_USERDATA);
        if not_laid_out && retries < MOST_RETRIES {
            SetWindowLongPtrW(window, GWLP_USERDATA, retries + 1);
            SetTimer(Some(window), RETRY_TIMER, RETRY_MILLISECONDS, None);
        }
    }
}

// ---- one pass ----

/// The look of the settings, or the resting look when their app has ended.
fn look_now() -> (Look, bool) {
    let owner = settings::owner();
    let resting = owner.process != 0 && lock().gone == Some(owner);
    (if resting { settings::resting_look() } else { settings::global_look() }, resting)
}

/// True when a taskbar was not laid out yet, so that another pass soon may find its window.
fn apply() -> bool {
    let Some(diagnostics) = com::diagnostics() else { return false };
    let thread = this_thread();
    let request = lock_request();
    let owed = lock().book.take_owed(thread);
    undo(owed);

    let (look, resting) = look_now();
    let looks = if resting { TaskbarLooks::default() } else { TaskbarLooks::read() };
    let not_laid_out = show_looks(diagnostics, thread, look, &looks);
    apply_rules(diagnostics, thread);
    undo_left_later();
    report(look.kind, request, resting);
    not_laid_out
}

fn report(look: Kind, request: u32, resting: bool) {
    let counts = lock().book.counts();
    settings::write_report(counts, look, request, resting);
}

fn undo(changes: Vec<Change>) {
    for mut change in changes.into_iter().filter(Change::is_made) {
        let _ = change.undo(); // it logs a failure, and there is nothing else to be done about it
    }
}

/// Whether an earlier build of the helper works in this process: an app that was updated leaves it behind until Explorer
/// restarts. The app has set it back to Windows' look, and XAML reports new elements only to the helper that attached
/// last. But it still follows the app, and when that ends it shows the resting look on the rectangles it knows, just as
/// this one does.
fn others_here() -> bool {
    let (own, mut last) = (attach::module().0 as isize, None);
    for _ in 0..64 {
        let Ok(window) = (unsafe { FindWindowExW(Some(HWND_MESSAGE), last, CLASS, None) }) else { return false };
        if window.is_invalid() {
            return false;
        }
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        if process == std::process::id() && unsafe { GetWindowLongPtrW(window, GWLP_HINSTANCE) } != own {
            return true;
        }
        last = Some(window);
    }
    false
}

/// Shows the look on this thread's rectangles: one in a taskbar with a look of its own gets that, the others `look`.
fn show_looks(diagnostics: &IXamlDiagnostics, thread: u32, look: Look, looks: &TaskbarLooks) -> bool {
    let config = config::current();
    let own_looks = !looks.list.is_empty();
    let work = lock().book.target_work(thread, own_looks);
    let taskbars = if own_looks { taskbar_windows(&config) } else { Vec::new() };
    let alone = work.is_empty() || !others_here();
    let mut property = None;
    let mut not_laid_out = false;
    for mut work in work {
        not_laid_out |= find_place(diagnostics, &config, &mut work, looks, &taskbars);
        let own = work.place.and_then(|place| looks.get(place.window));
        let look = own.unwrap_or(look);
        let kind = match (work.stroke, look.line) {
            (false, _) => look.kind,
            (true, true) => Kind::Windows,
            (true, false) => Kind::Clear,
        };
        let color = if work.stroke { 0 } else { look.color };

        let taken = lock().book.take_target(work.handle, thread);
        let Some(mut change) = taken else { continue };
        // Whatever happens, what is known of the element's own value goes back into the book.
        let result = guarded(Err(change::FAILED), || show(diagnostics, work.handle, &mut change, alone, &mut property, (kind, color)));
        if result.is_err() || config.verbose {
            log!(
                "apply {} look={} color={:08X} line={}{} hr=0x{:08X}",
                part(work.stroke),
                look.kind as u32,
                look.color,
                u8::from(look.line),
                if own.is_some() { " (taskbar entry)" } else { "" },
                code(&result)
            );
        }
        let unused = lock().book.finish_target(thread, &work, change, own.is_some(), code(&result));
        drop(unused);
    }
    not_laid_out
}

fn part(stroke: bool) -> &'static str {
    if stroke { "stroke" } else { "fill" }
}

/// Shows a look on one rectangle. `held` is what it showed before, and stays so when something fails.
fn show(
    diagnostics: &IXamlDiagnostics,
    handle: Handle,
    held: &mut Option<Change>,
    alone: bool,
    property: &mut Option<IInspectable>,
    (kind, color): (Kind, u32),
) -> Result<()> {
    if kind == Kind::Windows && alone && held.is_none() {
        return Ok(());
    }
    // What Windows shows may have changed since (its theme did), and then that is what comes back later. With an earlier
    // helper around there is no telling whose change it was, so what was there first counts, noted before it is needed.
    if alone && held.as_ref().is_some_and(|change| !change.is_made() || change.was_replaced()) {
        *held = None;
    }
    let brush = change::brush(kind, color);
    if held.is_none() && (brush.is_some() || !alone) {
        if property.is_none() {
            *property = Some(change::fill_property()?);
        }
        let Some(property) = property else { return Ok(()) };
        *held = Some(Change::note(&change::element_of(diagnostics, handle)?, property)?);
    }
    match (held.as_mut(), brush) {
        (Some(change), Some(brush)) => change.set_brush(brush)?,
        (Some(change), None) if change.is_made() => change.undo()?,
        _ => {}
    }
    if kind == Kind::Windows && alone {
        *held = None;
    }
    Ok(())
}

fn apply_rules(diagnostics: &IXamlDiagnostics, thread: u32) {
    let ((rules, generation), work) = {
        let state = lock();
        (state.book.rules(), state.book.style_work(thread))
    };
    for item in work {
        let Some(rule) = rules.list.get(item.rule) else { continue };
        let change = change::apply_rule(diagnostics, item.handle, rule).map_err(|error| error.0);
        let unwanted = lock().book.finish_style(&item, generation, change);
        if let Some(change) = unwanted {
            undo(vec![change]);
        }
    }
}

// ---- which taskbar a rectangle is in ----

/// A taskbar window of this process, with its size in XAML's units.
struct TaskbarWindow {
    window: isize,
    width: f64,
    height: f64,
}

/// Finds the window a rectangle is in: from its island, or else by the size of the taskbar around it. True when that size
/// was still zero.
fn find_place(
    diagnostics: &IXamlDiagnostics,
    config: &Config,
    work: &mut TargetWork,
    looks: &TaskbarLooks,
    taskbars: &[TaskbarWindow],
) -> bool {
    let holds =
        |place: &Place| taskbars.iter().any(|taskbar| taskbar.window == place.window) && place.by_size.is_none_or(|key| key == looks.key);
    if work.place.as_ref().is_some_and(holds) {
        return false;
    }
    work.place = None;
    if taskbars.is_empty() {
        return false;
    }
    if !config.match_by_size
        && let Some(window) =
            island_window(diagnostics, work.island).filter(|window| taskbars.iter().any(|taskbar| taskbar.window == *window))
    {
        log!("{} in the island of window {} ({} taskbar windows)", part(work.stroke), window as u32, taskbars.len());
        work.place = Some(Place { window, by_size: None });
        return false;
    }
    let Some((width, height)) = work.sizes.iter().find_map(|handle| size_of_element(diagnostics, *handle)) else { return false };
    if width < 1.0 || height < 1.0 {
        return true;
    }
    if let Some(window) = window_of_size(width, height, taskbars) {
        log!("{} in a {width:.1}x{height:.1} taskbar: window {} of {}", part(work.stroke), window as u32, taskbars.len());
        work.place = Some(Place { window, by_size: Some(looks.key) });
    }
    false
}

/// The one window of that size, to 2 units; `None` with several.
fn window_of_size(width: f64, height: f64, taskbars: &[TaskbarWindow]) -> Option<isize> {
    let mut fitting = taskbars.iter().filter(|taskbar| (taskbar.width - width).abs() <= 2.0 && (taskbar.height - height).abs() <= 2.0);
    let first = fitting.next()?;
    fitting.next().is_none().then_some(first.window)
}

fn size_of_element(diagnostics: &IXamlDiagnostics, handle: Handle) -> Option<(f64, f64)> {
    let element: IFrameworkElement = change::object_of(diagnostics, handle).ok()?.cast().ok()?;
    let (mut width, mut height) = (0.0, 0.0);
    let read = unsafe { element.get_ActualWidth(&mut width).is_ok() && element.get_ActualHeight(&mut height).is_ok() };
    read.then_some((width, height))
}

/// The top-level window an island is drawn in. The root of an island knows its own window, a child of that.
fn island_window(diagnostics: &IXamlDiagnostics, island: Handle) -> Option<isize> {
    let native: IDesktopWindowXamlSourceNative = change::object_of(diagnostics, island).ok()?.cast().ok()?;
    let mut window = HWND::default();
    unsafe {
        if native.get_WindowHandle(&mut window).is_err() || window.is_invalid() {
            return None;
        }
        Some(GetAncestor(window, GA_ROOT)).filter(|root| !root.is_invalid()).map(|root| root.0 as isize)
    }
}

fn taskbar_windows(config: &Config) -> Vec<TaskbarWindow> {
    struct Search<'a> {
        config: &'a Config,
        found: Vec<TaskbarWindow>,
    }
    unsafe extern "system" fn look_at(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: the search below, which outlives the call of EnumWindows.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        guarded(false, || {
            if let Some(taskbar) = taskbar(window, search.config) {
                search.found.push(taskbar);
            }
            search.found.len() < MOST_TASKBAR_WINDOWS
        })
        .into()
    }
    let mut search = Search { config, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(look_at), LPARAM(&raw mut search as isize));
    }
    search.found
}

fn taskbar(window: HWND, config: &Config) -> Option<TaskbarWindow> {
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        if process != std::process::id() {
            return None;
        }
        let mut name = [0; 128];
        let length = usize::try_from(GetClassNameW(window, &mut name)).ok()?;
        let class = String::from_utf16_lossy(name.get(..length)?);
        let is = |known: &str| known.eq_ignore_ascii_case(&class);
        if !is("Shell_TrayWnd") && !is("Shell_SecondaryTrayWnd") && !config.taskbar_classes.iter().any(|known| is(known)) {
            return None;
        }
        let mut bounds = RECT::default();
        GetWindowRect(window, &mut bounds).ok()?;
        let dpi = GetDpiForWindow(window);
        let scale = 96.0 / f64::from(if dpi == 0 { 96 } else { dpi });
        Some(TaskbarWindow {
            window: window.0 as isize,
            width: f64::from(bounds.right - bounds.left) * scale,
            height: f64::from(bounds.bottom - bounds.top) * scale,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_has_to_be_the_only_one() {
        let taskbar = |window, width| TaskbarWindow { window, width, height: 48.0 };
        let taskbars = [taskbar(1, 1920.0), taskbar(2, 2560.0), taskbar(3, 2561.0)];
        assert_eq!(window_of_size(1921.5, 47.0, &taskbars), Some(1));
        assert_eq!(window_of_size(1923.0, 48.0, &taskbars), None);
        assert_eq!(window_of_size(2560.0, 48.0, &taskbars), None, "two of that size");
    }

    #[test]
    fn this_process_has_no_taskbar_and_no_other_helper() {
        assert!(taskbar_windows(&Config::default()).is_empty());
        assert!(!others_here());
    }
}

//! The thread with the windows of groups and widgets.
//!
//! Each box is a see-through window owned by File Explorer's desktop window and kept at the bottom, so it stays when
//! everything else is minimized. Owned by a window of another program, it shares that one's input queue: a reason for
//! this thread to wait for nothing but messages.
//!
//! The state lives in a thread-local. Windows calls the window procedure again from inside many of its functions, so
//! whatever can do that (menus, dragging, moving the keyboard) is put in [`Later`] and runs once the state is free.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WAIT_FAILED, WPARAM};
use windows::Win32::Graphics::Direct2D::{ID2D1DCRenderTarget, ID2D1RenderTarget};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    DC_BRUSH, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetStockObject, HDC, ScreenToClient, SelectObject, SetBkColor, SetDCBrushColor,
    SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, RevokeDragDrop};
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetSystemMetricsForDpi, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DBLCLKS, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu,
    GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE, GWLP_USERDATA, GetCursorPos, GetWindow, GetWindowLongPtrW, HWND_BOTTOM, HWND_TOP, IDC_ARROW,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, MA_ACTIVATE,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
    PostMessageW, PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SM_CXDRAG, SM_CYDRAG, SPI_GETWHEELSCROLLLINES, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor, SetForegroundWindow, SetMenuDefaultItem,
    SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WINDOWPOS, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE,
    WM_CONTEXTMENU, WM_CTLCOLOREDIT, WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NOTIFY,
    WM_QUIT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_SYSKEYDOWN, WM_TIMECHANGE, WM_TIMER,
    WM_WINDOWPOSCHANGING, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use crate::access::{self, Ask, Part, Tree};
use crate::group::Group;
use crate::items::{self, Loaded};
use crate::layout::{self, Area, Display, Edges, Grid, Hit, Pixels, Placed, Saved, Snap, Step};
use crate::look::{Color, DesktopLook, Palette};
use crate::model::{DesktopSettings, DesktopWidget, DesktopWidgetKind, Edit, MAXIMUM_SIZE};
use crate::paint::{Face, Painter, Spot, WidgetScene};
use crate::screen::{self, text};
use crate::service::{GroupProblem, Shared, lock};
use crate::{drop, rename, tip, words};

const WAKE: u32 = WM_APP + 1;
const TIMER: usize = 1;
/// How often widgets ask for readings.
const SAMPLE: Duration = Duration::from_secs(2);
/// How often a missing desktop window is looked for after Explorer went away, before doing without.
const TRIES: u32 = 10;

pub(crate) enum Mail {
    /// The settings or the look changed.
    Refresh,
    Loaded(usize, Arc<AtomicBool>, Loaded),
    /// A reading is over.
    Read(usize, Arc<AtomicBool>),
    TryAgain,
    Quit,
    #[cfg(test)]
    Run(Box<dyn FnOnce() + Send>),
}

/// How other threads talk to the one with the windows.
#[derive(Default)]
pub(crate) struct Post {
    mail: Mutex<Vec<Mail>>,
    window: AtomicIsize,
}

impl Post {
    pub fn send(&self, mail: Mail) {
        lock(&self.mail).push(mail);
        // Without a window yet, or any more, the thread looks on its own.
        let window = self.window.load(Ordering::SeqCst);
        if window != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut _)), WAKE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// Starts the thread, which first waits for the one `before` it to take its windows away.
pub(crate) fn spawn(shared: Arc<Shared>, before: Option<JoinHandle<()>>) -> (Arc<Post>, Option<JoinHandle<()>>) {
    let post = Arc::new(Post::default());
    let (own, for_problem) = (post.clone(), shared.clone());
    let thread = std::thread::Builder::new().name("Desktop".to_owned()).spawn(move || {
        if let Some(before) = before {
            let _ = before.join();
        }
        run(&shared, &own);
    });
    if thread.is_err() {
        for_problem.set_problem(Some(NOT_SHOWN.to_owned()));
    }
    (post, thread.ok())
}

const NOT_SHOWN: &str = "Windows didn't let Soltex show groups and widgets on the desktop.";

struct Ole;

impl Drop for Ole {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

fn run(shared: &Arc<Shared>, post: &Arc<Post>) {
    (shared.stage.enter)();
    // Every display at its own scale, whatever the app is.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let ole = unsafe { OleInitialize(None) }.is_ok().then_some(Ole);
    match Desk::new(shared.clone(), post.clone()) {
        Ok(desk) => DESK.set(Some(desk)),
        Err(_) => {
            shared.set_problem(Some(NOT_SHOWN.to_owned()));
            return;
        }
    }
    act(Desk::refresh);
    act(Desk::open_mail);
    pump();
    post.window.store(0, Ordering::SeqCst);
    // Taken out first: closing windows calls the window procedure, which must find nothing.
    let desk = DESK.take();
    drop_desk(desk);
    tip::end();
    drop::end();
    shared.set_groups(Vec::new());
    shared.set_problem(None);
    std::mem::drop(ole);
}

fn drop_desk(desk: Option<Desk>) {
    if let Some(mut desk) = desk {
        for surface in desk.surfaces.drain(..) {
            surface.close();
        }
        unsafe {
            let _ = KillTimer(Some(desk.events), TIMER);
            SetWindowLongPtrW(desk.events, GWLP_USERDATA, 0);
            let _ = DestroyWindow(desk.events);
        }
    }
}

fn pump() {
    let mut message = MSG::default();
    loop {
        let (ids, handles) = with(|desk| desk.watches()).unwrap_or_default();
        let woken = unsafe { MsgWaitForMultipleObjectsEx(Some(&handles), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if let Some(id) = ids.get(woken.0 as usize) {
            act(|desk| desk.folder_changed(*id));
        } else if woken == WAIT_FAILED {
            act(Desk::forget_watches);
        }
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                return;
            }
            tip::relay(&message);
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

thread_local! {
    static DESK: RefCell<Option<Desk>> = const { RefCell::new(None) };
    /// What Windows said while the state was in use: drawing and moving windows let messages from other programs in.
    static MISSED: RefCell<VecDeque<Work>> = const { RefCell::new(VecDeque::new()) };
}

type Work = Box<dyn FnOnce(&mut Desk)>;

fn busy() -> bool {
    DESK.try_with(|desk| desk.try_borrow_mut().is_err()).unwrap_or(false)
}

/// The state, unless it is in use further up the stack or already gone.
pub(crate) fn with<T>(work: impl FnOnce(&mut Desk) -> T) -> Option<T> {
    let done = DESK.try_with(|desk| desk.try_borrow_mut().ok()?.as_mut().map(work)).ok().flatten();
    while !busy() {
        let Some(missed) = MISSED.try_with(|missed| missed.borrow_mut().pop_front()).ok().flatten() else { break };
        act(missed);
    }
    done
}

/// As [`act`], for what Windows says only once: waits until the state is free. Input that comes meanwhile is the echo of
/// what is being done, and is dropped.
fn must(work: impl FnOnce(&mut Desk) + 'static) {
    if busy() { MISSED.with(|missed| missed.borrow_mut().push_back(Box::new(work))) } else { act(work) }
}

/// Changes something, shows it, and then does what had to wait until the state was free.
pub(crate) fn act(work: impl FnOnce(&mut Desk)) {
    let later = with(|desk| {
        work(desk);
        desk.finish();
        std::mem::take(&mut desk.later)
    });
    for later in later.into_iter().flatten() {
        later.run();
    }
}

/// What can call the window procedure and so has to run without the state.
pub(crate) enum Later {
    #[cfg(test)]
    Run(Box<dyn FnOnce() + Send>),
    Focus(HWND),
    Menu {
        window: HWND,
        id: usize,
        item: Option<usize>,
        at: POINT,
    },
    Drag {
        window: HWND,
        path: String,
        folder: Option<String>,
    },
    Rename {
        id: usize,
        window: HWND,
        title: String,
        rect: Pixels,
        scale: f64,
    },
}

impl Later {
    fn run(self) {
        match self {
            #[cfg(test)]
            Self::Run(work) => work(),
            Self::Focus(window) => focus(window),
            Self::Menu { window, id, item, at } => {
                focus(window);
                let entries = with(|desk| desk.menu(id, item)).unwrap_or_default();
                if let Some(command) = choose(window, &entries, at) {
                    act(|desk| desk.command(id, item, command));
                }
            }
            Self::Drag { window, path, folder } => {
                drop::drag(window, &path, folder.as_deref());
                act(|desk| desk.dragging = None);
            }
            Self::Rename { id, window, title, rect, scale } => rename::open(window, id, &title, rect, scale),
        }
    }
}

/// Brings the keyboard to a box. Windows allows it only while this app, or nobody, has it.
fn focus(window: HWND) {
    unsafe {
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(window));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Open = 1,
    Show,
    Remove,
    Rename,
    Roll,
    OpenFolder,
    Arrange,
}

/// A line of a menu; `None` is a separator.
type Entry = Option<(Command, &'static str, bool)>;

fn choose(window: HWND, entries: &[Entry], at: POINT) -> Option<Command> {
    if entries.is_empty() {
        return None;
    }
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for entry in entries {
            let _ = match entry {
                Some((command, words, on)) => {
                    let flags = if *on { MF_STRING | MF_CHECKED } else { MF_STRING };
                    AppendMenuW(menu, flags, *command as usize, PCWSTR(text(words).as_ptr()))
                }
                None => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
        }
        if let Some(Some((Command::Open, ..))) = entries.first() {
            let _ = SetMenuDefaultItem(menu, Command::Open as u32, 0);
        }
        let chosen = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, window, None).0;
        let _ = DestroyMenu(menu);
        entries.iter().flatten().map(|(command, ..)| *command).find(|command| *command as i32 == chosen)
    }
}

struct Widget {
    widget: DesktopWidget,
    face: Face,
    /// Follows its text.
    size: (f32, f32),
}

enum Body {
    Group(Box<Group>),
    Widget(Widget),
}

struct Surface {
    id: usize,
    window: HWND,
    placed: Placed,
    body: Body,
    tree: access::Shared,
    /// An assistive tool asked about it.
    watched: bool,
    /// Has to be drawn again.
    dirty: bool,
    /// What an assistive tool sees may have changed.
    moved: bool,
    focused: bool,
}

impl Surface {
    fn group(&self) -> Option<&Group> {
        if let Body::Group(group) = &self.body { Some(group) } else { None }
    }

    fn group_mut(&mut self) -> Option<&mut Group> {
        if let Body::Group(group) = &mut self.body { Some(group) } else { None }
    }

    fn name(&self) -> String {
        match &self.body {
            Body::Group(group) => format!("Desktop group {}", group.group.title),
            Body::Widget(widget) => format!("{} widget", widget.widget.kind.name()),
        }
    }

    fn saved(&self) -> Saved {
        match &self.body {
            Body::Group(group) => {
                let g = &group.group;
                Saved { left: g.left, top: g.top, width: g.width, height: group.height(), scale: g.scale }
            }
            Body::Widget(Widget { widget, size, .. }) => {
                Saved { left: widget.left, top: widget.top, width: size.0.into(), height: size.1.into(), scale: widget.scale }
            }
        }
    }

    /// Its size in device-independent pixels, from the real one.
    fn size(&self) -> (f32, f32) {
        let dip = |pixels: i32| (f64::from(pixels) / self.placed.scale) as f32;
        (dip(self.placed.rect.width()), dip(self.placed.rect.height()))
    }

    fn grid(&self) -> Option<Grid> {
        let (width, height) = self.size();
        self.group().map(|group| group.grid(width, height))
    }

    fn close(self) {
        unsafe {
            // Zero, so its end isn't taken for one Explorer brought about.
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = RevokeDragDrop(self.window);
            if self.watched {
                access::release(self.window);
            }
            let _ = DestroyWindow(self.window);
        }
    }

    fn tree(&self) -> Tree {
        let (placed, rect) = (self.placed, self.placed.rect);
        let to_screen = |area: &Area| {
            let pixel = |dip: f32| (f64::from(dip) * placed.scale).round() as i32;
            Pixels {
                left: rect.left + pixel(area.left),
                top: rect.top + pixel(area.top),
                right: rect.left + pixel(area.right),
                bottom: rect.top + pixel(area.bottom),
            }
        };
        let mut tree = Tree { window: self.window.0 as isize, name: self.name(), rect, focused: self.focused, ..Default::default() };
        match (&self.body, self.grid()) {
            (Body::Group(group), Some(grid)) => {
                tree.header = Some((group.group.title.clone(), to_screen(&grid.header())));
                tree.rolled = group.group.rolled_up;
                tree.parts = group.parts(&grid, to_screen);
                tree.spot = match group.spot {
                    Some(Spot::Item(index)) => group.key(index),
                    Some(Spot::Header) => Some(access::HEADER_KEY),
                    None => None,
                };
            }
            (Body::Widget(widget), _) => {
                let half = rect.height() / 2;
                let line = |(row, name): (i32, String)| {
                    let line = Pixels::new(rect.left, rect.top + row * half, rect.width(), half);
                    Part { key: row + 1, name, help: String::new(), rect: line, in_view: true }
                };
                tree.parts = (0..).zip(widget.face.lines()).map(line).collect();
            }
            _ => {}
        }
        tree
    }
}

/// What a held mouse button does.
#[derive(Clone, Copy, Debug)]
enum Doing {
    /// Rolls up or down when let go where it was pressed.
    Header,
    /// Drags the item once the pointer moves.
    Item(usize),
    /// Scrolls, from where it was.
    Thumb(f32),
    /// Moves the box. Where the pointer holds it, in device-independent pixels.
    Move(f64, f64),
    Resize(Edges),
}

#[derive(Clone, Copy, Debug)]
struct Press {
    id: usize,
    doing: Doing,
    /// Where the button went down, on the screens.
    at: POINT,
    start: Placed,
    /// The pointer went far enough to mean it.
    moved: bool,
}

pub(crate) struct Desk {
    shared: Arc<Shared>,
    post: Arc<Post>,
    /// A window nobody sees: Windows tells it about displays, Explorer and the time.
    events: HWND,
    settings: DesktopSettings,
    look: DesktopLook,
    palette: Palette,
    painter: Painter,
    canvas: Option<ID2D1DCRenderTarget>,
    displays: Vec<Display>,
    surfaces: Vec<Surface>,
    next_id: usize,
    press: Option<Press>,
    /// Shows where the keyboard is; clicking hides it.
    keyboard: bool,
    /// The group an item is being dragged out of.
    dragging: Option<usize>,
    /// Displays, taskbar or Explorer changed: look at everything once it has settled.
    settle: Option<Instant>,
    /// Boxes went away with Explorer, or could not be made.
    rebuild: Option<Instant>,
    tries: u32,
    devices: Option<Instant>,
    minute: Option<Instant>,
    sample: Option<Instant>,
    /// The deadline the timer is set to.
    armed: Option<Instant>,
    later: Vec<Later>,
}

const BOX_NAME: &str = "Soltex.Desktop.Box";
const BOX: PCWSTR = w!("Soltex.Desktop.Box");
const EVENTS: PCWSTR = w!("Soltex.Desktop.Events");

pub(crate) fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }.map(Into::into).unwrap_or_default()
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let class = |name: PCWSTR, procedure| WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: procedure,
            hInstance: instance(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&class(BOX, Some(box_procedure)));
            RegisterClassExW(&class(EVENTS, Some(events_procedure)));
        }
    });
}

impl Desk {
    fn new(shared: Arc<Shared>, post: Arc<Post>) -> Result<Self> {
        register();
        let (_, look) = shared.settings();
        let painter = Painter::new()?;
        let events = unsafe {
            // Not a message-only window: those don't hear what is told to everyone.
            CreateWindowExW(WS_EX_TOOLWINDOW, EVENTS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance()), None)?
        };
        unsafe {
            SetWindowLongPtrW(events, GWLP_USERDATA, 1);
            // Explorer is less trusted than an app run as administrator, which would not hear it otherwise.
            let _ = windows::Win32::UI::WindowsAndMessaging::ChangeWindowMessageFilterEx(
                events,
                screen::explorer_started(),
                MSGFLT_ALLOW,
                None,
            );
        }
        post.window.store(events.0 as isize, Ordering::SeqCst);
        Ok(Self {
            shared,
            post,
            events,
            settings: DesktopSettings::default(),
            look,
            palette: Palette::new(&look),
            painter,
            canvas: None,
            displays: screen::displays(),
            surfaces: Vec::new(),
            next_id: 1,
            press: None,
            keyboard: false,
            dragging: None,
            settle: None,
            rebuild: None,
            tries: 0,
            devices: None,
            minute: None,
            sample: None,
            armed: None,
            later: Vec::new(),
        })
    }

    fn at(&self, id: usize) -> Option<usize> {
        self.surfaces.iter().position(|surface| surface.id == id)
    }

    fn surface(&mut self, id: usize) -> Option<&mut Surface> {
        self.surfaces.iter_mut().find(|surface| surface.id == id)
    }

    fn arranging(&self) -> bool {
        self.settings.arrange.0
    }

    // Settings and mail

    fn open_mail(&mut self) {
        let mails = std::mem::take(&mut *lock(&self.post.mail));
        for mail in mails {
            match mail {
                Mail::Refresh => self.refresh(),
                Mail::Loaded(id, reading, loaded) => self.loaded(id, &reading, loaded),
                Mail::Read(id, reading) => {
                    let again = self.surface(id).and_then(Surface::group_mut).is_some_and(|group| group.reads(&reading) && group.ended());
                    if again {
                        self.read(id);
                    }
                }
                Mail::TryAgain => self.look_again(true),
                Mail::Quit => unsafe {
                    let _ = EndMenu();
                    PostQuitMessage(0);
                },
                #[cfg(test)]
                Mail::Run(work) => self.later.push(Later::Run(work)),
            }
        }
    }

    /// Brings the boxes in line with the settings.
    fn refresh(&mut self) {
        let (settings, look) = self.shared.settings();
        if look != self.look {
            (self.look, self.palette) = (look, Palette::new(&look));
            self.surfaces.iter_mut().for_each(|surface| surface.dirty = true);
        }
        if settings.arrange != self.settings.arrange {
            self.surfaces.iter_mut().for_each(|surface| surface.dirty = true);
        }
        self.settings = settings;
        self.fit();
    }

    fn fit(&mut self) {
        let settings = self.settings.clone();
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.surfaces).into_iter().partition(|surface| match &surface.body {
            Body::Group(group) => settings.groups.get(&group.group.id).is_some(),
            Body::Widget(widget) => settings.widgets.shows(widget.widget.kind),
        });
        self.surfaces = kept;
        for surface in gone {
            if self.press.is_some_and(|press| press.id == surface.id) {
                self.press = None;
            }
            surface.close();
        }
        // While boxes wait for Explorer to come back, new ones wait with them.
        if self.rebuild.is_some() {
            return;
        }
        for group in settings.groups.iter() {
            let known = self.surfaces.iter_mut().find(|surface| surface.group().is_some_and(|shown| shown.group.id == group.id));
            let Some(surface) = known else {
                self.open(Body::Group(Box::new(Group::new(group.clone()))));
                continue;
            };
            let id = surface.id;
            let Some(shown) = surface.group_mut().filter(|shown| shown.group != *group) else { continue };
            let other_items = shown.group.items != group.items;
            let other_folder = shown.group.folder != group.folder;
            let old = std::mem::replace(&mut shown.group, group.clone());
            if other_folder {
                shown.abandon();
                (shown.watch, shown.read) = (None, false);
            }
            if old.title != group.title {
                let title = text(&surface.name());
                unsafe {
                    let _ = SetWindowTextW(surface.window, PCWSTR(title.as_ptr()));
                }
            }
            (surface.dirty, surface.moved) = (true, true);
            self.settle_in(id);
            if other_folder || other_items {
                self.read(id);
            }
        }
        for widget in settings.widgets.iter() {
            let known = self.surfaces.iter_mut().find_map(|surface| match &mut surface.body {
                Body::Widget(shown) if shown.widget.kind == widget.kind => Some((surface.id, shown)),
                _ => None,
            });
            if let Some((id, shown)) = known {
                if shown.widget != *widget {
                    shown.widget = widget.clone();
                    self.settle_in(id);
                }
            } else {
                let face = self.face(widget.kind);
                let size = self.painter.widget_size(&face);
                self.open(Body::Widget(Widget { widget: widget.clone(), face, size }));
            }
        }
        self.schedule();
        self.report();
    }

    /// Tells the app which groups can't show their folder.
    fn report(&self) {
        let problem = |group: &Group| Some(GroupProblem { id: group.group.id.clone(), problem: group.problem()? });
        self.shared.set_groups(self.surfaces.iter().filter_map(Surface::group).filter_map(problem).collect());
    }

    fn edit(&mut self, edit: Edit) {
        self.shared.edit(edit);
        self.refresh();
    }

    // Boxes

    /// Makes the window of a box and shows it.
    fn open(&mut self, body: Body) {
        let id = self.next_id;
        self.next_id += 1;
        let mut surface = Surface {
            id,
            window: HWND::default(),
            placed: Placed::default(),
            body,
            tree: access::Shared::default(),
            watched: false,
            dirty: true,
            moved: true,
            focused: false,
        };
        surface.placed = layout::place(&surface.saved(), &self.displays);
        let (name, rect) = (text(&surface.name()), surface.placed.rect);
        let made = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                BOX,
                PCWSTR(name.as_ptr()),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                screen::desktop_window(),
                None,
                Some(instance()),
                None,
            )
        };
        let Ok(window) = made else {
            self.shared.set_problem(Some(NOT_SHOWN.to_owned()));
            return;
        };
        self.shared.set_problem(None);
        surface.window = window;
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, id as isize) };
        let group = surface.group().is_some();
        if group {
            drop::register(window, id);
        }
        self.surfaces.push(surface);
        self.paint(self.surfaces.len() - 1);
        unsafe {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
        if group {
            self.read(id);
        }
    }

    /// Puts a box where the settings and the displays want it, unless it is being moved right now.
    fn settle_in(&mut self, id: usize) {
        if self.press.is_some_and(|press| press.id == id && press.moved) {
            return;
        }
        let Some(at) = self.at(id) else { return };
        let placed = layout::place(&self.surfaces[at].saved(), &self.displays);
        self.put(at, placed);
    }

    /// Moves a box, drawing it again only when its size or scale is another.
    fn put(&mut self, at: usize, placed: Placed) {
        let surface = &mut self.surfaces[at];
        let (before, rect) = (surface.placed, placed.rect);
        if before == placed {
            return;
        }
        (surface.placed, surface.moved) = (placed, true);
        if (before.rect.width(), before.rect.height(), before.scale) != (rect.width(), rect.height(), placed.scale) {
            surface.dirty = true;
            if before.scale != placed.scale && surface.group().is_some() {
                // Pictures for the new scale.
                let id = surface.id;
                self.read(id);
            }
        } else {
            let flags = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER;
            let _ = unsafe { SetWindowPos(surface.window, None, rect.left, rect.top, 0, 0, flags) };
        }
    }

    /// Draws a box into its window.
    fn paint(&mut self, at: usize) {
        let focused = self.surfaces[at].focused;
        for _ in 0..2 {
            let canvas = match &self.canvas {
                Some(canvas) => canvas.clone(),
                None => match unsafe { self.painter.factory().CreateDCRenderTarget(&Painter::target(1.0)) } {
                    Ok(canvas) => self.canvas.insert(canvas).clone(),
                    Err(_) => return,
                },
            };
            let surface = &self.surfaces[at];
            let arranging = self.settings.arrange.0;
            let (width, height) = surface.size();
            let drawn = present(&canvas, surface.window, &surface.placed, |target| match &surface.body {
                Body::Group(group) => {
                    let mut scene = group.scene(group.grid(width, height), focused, arranging);
                    // A click on the header is not the keyboard being there.
                    scene.spot = scene.spot.filter(|spot| *spot != Spot::Header || self.keyboard);
                    self.painter.group(target, &self.palette, &scene)
                }
                Body::Widget(widget) => {
                    let scene = WidgetScene { face: &widget.face, width, height, focused: focused && self.keyboard, arranging };
                    self.painter.widget(target, &self.palette, &scene)
                }
            });
            if drawn.is_ok() {
                break;
            }
            // The surface to draw on was lost; a new one works.
            self.canvas = None;
        }
        self.surfaces[at].dirty = false;
    }

    /// Shows what changed and sets the timer for what comes next.
    fn finish(&mut self) {
        for at in 0..self.surfaces.len() {
            if self.surfaces[at].dirty {
                self.paint(at);
                self.surfaces[at].moved = true;
            }
            let surface = &mut self.surfaces[at];
            if std::mem::take(&mut surface.moved) && surface.watched {
                access::update(&surface.tree, surface.tree());
            }
        }
        self.arm();
    }

    // Time

    fn arm(&mut self) {
        let groups = self.surfaces.iter().filter_map(Surface::group).flat_map(|group| [group.settle.due(), group.retry]);
        let own = [self.settle, self.rebuild, self.devices, self.minute, self.sample];
        let next = groups.chain(own).flatten().min();
        if next == self.armed {
            return;
        }
        self.armed = next;
        unsafe {
            match next {
                Some(next) => {
                    let wait = next.saturating_duration_since(Instant::now()).as_millis().clamp(1, 60_000_000) as u32 + 1;
                    SetTimer(Some(self.events), TIMER, wait, None);
                }
                None => {
                    let _ = KillTimer(Some(self.events), TIMER);
                }
            }
        }
    }

    /// Does everything whose time has come.
    fn tick(&mut self) {
        // Set again by `arm`, even to the same moment should Windows have been early.
        self.armed = None;
        let now = Instant::now();
        let due = |deadline: &mut Option<Instant>| deadline.take_if(|deadline| *deadline <= now).is_some();
        if due(&mut self.settle) {
            self.settled();
        }
        if due(&mut self.rebuild) {
            self.make_again();
        }
        if due(&mut self.devices) {
            self.look_again(false);
        }
        if due(&mut self.minute) || due(&mut self.sample) {
            self.show_faces();
            self.schedule();
        }
        let ready: Vec<usize> = self
            .surfaces
            .iter_mut()
            .filter_map(|surface| {
                let id = surface.id;
                let group = surface.group_mut()?;
                let changed = group.settle.take(now);
                if changed && !group.watch.as_ref().is_some_and(items::Watch::again) {
                    // No longer told about changes; the next reading watches anew.
                    group.watch = None;
                }
                (changed || group.retry.is_some_and(|retry| retry <= now)).then_some(id)
            })
            .collect();
        ready.into_iter().for_each(|id| self.read(id));
    }

    /// Wakes for the clock and the readings only while a widget shows them.
    fn schedule(&mut self) {
        let shows = |kind| self.settings.widgets.shows(kind);
        let now = Instant::now();
        let minute = shows(DesktopWidgetKind::Clock).then(|| now + Duration::from_millis(words::until_next_minute(&words::now())));
        let sampled = shows(DesktopWidgetKind::System) || shows(DesktopWidgetKind::Network);
        self.minute = minute;
        self.sample = if sampled { self.sample.or(Some(now + SAMPLE)) } else { None };
    }

    fn face(&self, kind: DesktopWidgetKind) -> Face {
        match kind {
            DesktopWidgetKind::Clock => {
                let now = words::now();
                Face::Clock { time: words::time(&now), date: words::date(&now) }
            }
            DesktopWidgetKind::System => {
                let readings = self.shared.readings();
                // What is shown has no decimals, so neither has what is compared.
                Face::System { cpu: readings.cpu_percent.map(f64::round), memory: readings.memory_percent.map(f64::round) }
            }
            DesktopWidgetKind::Network => {
                let readings = self.shared.readings();
                Face::Network { down: words::rate(readings.received_per_second), up: words::rate(readings.sent_per_second) }
            }
        }
    }

    fn show_faces(&mut self) {
        for at in 0..self.surfaces.len() {
            let Body::Widget(Widget { widget, face, .. }) = &self.surfaces[at].body else { continue };
            let new = self.face(widget.kind);
            if new == *face {
                continue;
            }
            let size = self.painter.widget_size(&new);
            let id = self.surfaces[at].id;
            if let Body::Widget(shown) = &mut self.surfaces[at].body {
                (shown.face, shown.size) = (new, size);
            }
            self.surfaces[at].dirty = true;
            self.settle_in(id);
        }
    }

    // Explorer, displays, disks

    /// Looks at the displays and Explorer after they changed and came to rest.
    fn settled(&mut self) {
        let desktop = screen::desktop_window();
        let lost = self.surfaces.iter().any(|surface| unsafe {
            !IsWindow(Some(surface.window)).as_bool()
                || desktop.is_some() && GetWindow(surface.window, GW_OWNER).ok().filter(|owner| !owner.is_invalid()) != desktop
        });
        if lost {
            self.tries = 0;
            self.make_again();
            return;
        }
        let displays = screen::displays();
        if !displays.is_empty() && displays != self.displays {
            self.displays = displays;
            let all: Vec<usize> = self.surfaces.iter().map(|surface| surface.id).collect();
            all.into_iter().for_each(|id| self.settle_in(id));
        }
    }

    /// Explorer took a box with it as it ended.
    fn lost(&mut self, id: usize) {
        if let Some(at) = self.at(id) {
            self.surfaces.remove(at);
            self.tries = 0;
            self.rebuild = Some(Instant::now() + self.shared.stage.settle);
        }
    }

    /// Makes every box anew, owned by the desktop window there is now.
    fn make_again(&mut self) {
        if screen::desktop_window().is_none() && self.tries < TRIES {
            self.tries += 1;
            self.rebuild = Some(Instant::now() + self.shared.stage.settle);
            return;
        }
        self.rebuild = None;
        self.press = None;
        self.surfaces.drain(..).for_each(Surface::close);
        self.displays = screen::displays();
        self.fit();
    }

    /// Reads groups again whose folder or items may be back, or all of them.
    fn look_again(&mut self, all: bool) {
        let missing = |group: &Group| group.contents.trouble.is_some() || group.contents.entries.len() < group.group.items.len();
        let ids: Vec<usize> = self
            .surfaces
            .iter()
            .filter(|surface| surface.group().is_some_and(|group| all || missing(group)))
            .map(|surface| surface.id)
            .collect();
        ids.into_iter().for_each(|id| self.read(id));
    }

    // Items

    /// The folders to wait for: those not already known to have changed.
    fn watches(&self) -> (Vec<usize>, Vec<HANDLE>) {
        let watch = |surface: &Surface| {
            let group = surface.group().filter(|group| group.settle.due().is_none())?;
            Some((surface.id, group.watch.as_ref()?.handle()))
        };
        self.surfaces.iter().filter_map(watch).unzip()
    }

    fn folder_changed(&mut self, id: usize) {
        if let Some(group) = self.surface(id).and_then(Surface::group_mut) {
            group.settle.changed(Instant::now());
        }
    }

    fn forget_watches(&mut self) {
        self.surfaces.iter_mut().filter_map(Surface::group_mut).for_each(|group| group.watch = None);
    }

    /// Reads the items of a group on a thread that ends with it.
    fn read(&mut self, id: usize) {
        let post = self.post.clone();
        #[cfg(test)]
        let reads = self.shared.stage.reads.clone();
        let Some(surface) = self.surface(id) else { return };
        let scale = surface.placed.scale;
        let Some(group) = surface.group_mut() else { return };
        let Some((job, wanted)) = group.read(scale) else { return };
        #[cfg(test)]
        reads.fetch_add(1, Ordering::Relaxed);
        let started = std::thread::Builder::new().name("Desktop group".to_owned()).spawn(move || {
            items::load(job, |loaded| {
                let still = wanted.load(Ordering::Relaxed);
                if still {
                    post.send(Mail::Loaded(id, wanted.clone(), loaded));
                }
                still
            });
            post.send(Mail::Read(id, wanted));
        });
        if started.is_err() {
            group.abandon();
        }
    }

    fn loaded(&mut self, id: usize, reading: &Arc<AtomicBool>, loaded: Loaded) {
        let Some(surface) = self.surface(id) else { return };
        let Some(group) = surface.group_mut().filter(|group| group.reads(reading)) else { return };
        match loaded {
            Loaded::Contents(contents, watch) => {
                if group.show(contents, watch, Instant::now()) {
                    let open = !group.group.rolled_up;
                    (surface.dirty, surface.moved) = (open, true);
                    self.report();
                }
            }
            Loaded::Icons(icons) => {
                group.add_icons(icons);
                surface.dirty |= !surface.group().is_some_and(|group| group.group.rolled_up);
            }
        }
    }

    // Pointer

    fn hit(&self, at: usize, x: f32, y: f32) -> Hit {
        self.surfaces[at].grid().map_or(Hit::Empty, |grid| grid.hit(x, y, self.arranging()))
    }

    /// A point of a mouse message in device-independent pixels.
    fn point(&self, at: usize, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = parts(lparam);
        let scale = self.surfaces[at].placed.scale;
        ((f64::from(x) / scale) as f32, (f64::from(y) / scale) as f32)
    }

    fn pressed(&mut self, id: usize, lparam: LPARAM, double: bool) {
        let Some(at) = self.at(id) else { return };
        let (x, y) = self.point(at, lparam);
        let hit = self.hit(at, x, y);
        self.keyboard = false;
        self.surfaces.iter_mut().filter(|surface| surface.focused).for_each(|surface| surface.dirty = true);
        let arranging = self.arranging();
        let surface = &mut self.surfaces[at];
        let (window, start) = (surface.window, surface.placed);
        self.later.push(Later::Focus(window));
        let mut pointer = POINT { x: parts(lparam).0, y: parts(lparam).1 };
        unsafe {
            let _ = ClientToScreen(window, &mut pointer);
        }
        let grab = Doing::Move(f64::from(x), f64::from(y));
        let doing = if let Some(group) = surface.group_mut() {
            if let Hit::Item(index) = hit {
                group.spot = Some(Spot::Item(index));
            } else if !matches!(hit, Hit::Thumb | Hit::Bar(_)) {
                group.spot = None;
            }
            surface.dirty = true;
            match hit {
                Hit::Edge(edges) => Some(Doing::Resize(edges)),
                Hit::Header | Hit::Empty if arranging => Some(grab),
                Hit::Header => (!double).then_some(Doing::Header),
                Hit::Item(index) if double => {
                    self.open_item(id, index);
                    None
                }
                Hit::Item(index) => Some(Doing::Item(index)),
                Hit::Thumb => surface.grid().map(|grid| Doing::Thumb(grid.scroll)),
                Hit::Bar(up) => {
                    self.scroll(id, if up { -0.9 } else { 0.9 }, true);
                    None
                }
                Hit::Empty => None,
            }
        } else {
            arranging.then_some(grab)
        };
        if let Some(doing) = doing {
            self.press = Some(Press { id, doing, at: pointer, start, moved: false });
            unsafe { SetCapture(window) };
        }
    }

    fn pointer_moved(&mut self, id: usize, lparam: LPARAM) {
        let Some(at) = self.at(id) else { return };
        let window = self.surfaces[at].window;
        let Some(mut press) = self.press.filter(|press| press.id == id) else {
            let (x, y) = self.point(at, lparam);
            let hit = Some(self.hit(at, x, y));
            let surface = &mut self.surfaces[at];
            if let Some(group) = surface.group_mut().filter(|group| group.hover != hit) {
                let item = |hit: Option<Hit>| matches!(hit, Some(Hit::Item(_)));
                if item(group.hover) || item(hit) {
                    tip::hide();
                }
                group.hover = hit;
                surface.dirty = true;
                let mut leave =
                    TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: window, dwHoverTime: 0 };
                let _ = unsafe { TrackMouseEvent(&mut leave) };
            }
            return;
        };
        let mut pointer = POINT { x: parts(lparam).0, y: parts(lparam).1 };
        unsafe {
            let _ = ClientToScreen(window, &mut pointer);
        }
        let (dx, dy) = (pointer.x - press.at.x, pointer.y - press.at.y);
        if !press.moved {
            let dpi = (96.0 * press.start.scale) as u32;
            let (far_x, far_y) = unsafe { (GetSystemMetricsForDpi(SM_CXDRAG, dpi), GetSystemMetricsForDpi(SM_CYDRAG, dpi)) };
            if dx.abs() < far_x && dy.abs() < far_y {
                return;
            }
            press.moved = true;
            self.press = Some(press);
        }
        match press.doing {
            Doing::Header => {}
            Doing::Item(index) => {
                self.press = None;
                let _ = unsafe { ReleaseCapture() };
                self.drag_out(id, index);
            }
            Doing::Thumb(from) => {
                if let Some(to) = self.surfaces[at].grid().map(|grid| grid.dragged(from, (f64::from(dy) / press.start.scale) as f32)) {
                    self.scroll_to(id, to);
                }
            }
            Doing::Move(x, y) => {
                let display = layout::display_at(&self.displays, (pointer.x, pointer.y)).copied();
                let (scale, work) = display.map_or((press.start.scale, None), |display| (display.scale, Some(display.work)));
                let saved = self.surfaces[at].saved();
                let (width, height) = layout::pixel_size(saved.width, saved.height, scale);
                let rect = Pixels::new(pointer.x - (x * scale).round() as i32, pointer.y - (y * scale).round() as i32, width, height);
                let rect = self.snap(id, work, scale).map_or(rect, |(others, work)| Snap { others: &others, work, scale }.moved(&rect));
                self.put(at, Placed { rect, scale });
            }
            Doing::Resize(edges) => {
                let scale = press.start.scale;
                let work = layout::display_at(&self.displays, (pointer.x, pointer.y)).map(|display| display.work);
                let rect = layout::resize(&press.start.rect, edges, (dx, dy), scale);
                let rect = self.snap(id, work, scale).map_or(rect, |(others, work)| {
                    layout::at_least(Snap { others: &others, work, scale }.resized(&rect, edges), edges, scale)
                });
                self.put(at, Placed { rect: self.resized(at, rect, edges, scale), scale });
            }
        }
    }

    /// A rolled up group keeps its height, and none gets larger than what is saved.
    fn resized(&self, at: usize, mut rect: Pixels, edges: Edges, scale: f64) -> Pixels {
        let now = self.surfaces[at].placed.rect;
        let (most, _) = layout::pixel_size(MAXIMUM_SIZE, MAXIMUM_SIZE, scale);
        if self.surfaces[at].group().is_some_and(|group| group.group.rolled_up) {
            (rect.top, rect.bottom) = (now.top, now.bottom);
        }
        if rect.width() > most {
            if edges.left { rect.left = rect.right - most } else { rect.right = rect.left + most }
        }
        if rect.height() > most {
            if edges.top { rect.top = rect.bottom - most } else { rect.bottom = rect.top + most }
        }
        rect
    }

    /// What to line up with; nothing while Alt is held.
    fn snap(&self, id: usize, work: Option<Pixels>, _scale: f64) -> Option<(Vec<Pixels>, Pixels)> {
        let others = self.surfaces.iter().filter(|surface| surface.id != id).map(|surface| surface.placed.rect).collect();
        work.filter(|_| !held(VK_MENU)).map(|work| (others, work))
    }

    fn released(&mut self, id: usize, lparam: LPARAM) {
        let Some(press) = self.press.take_if(|press| press.id == id) else { return };
        let _ = unsafe { ReleaseCapture() };
        let Some(at) = self.at(id) else { return };
        match press.doing {
            Doing::Header => {
                let (x, y) = self.point(at, lparam);
                if self.hit(at, x, y) == Hit::Header {
                    self.roll(id, None);
                }
            }
            Doing::Move(..) | Doing::Resize(_) if press.moved => self.placed(id),
            _ => {}
        }
    }

    /// Saves where a box is now, first bringing back one that was left mostly off the screens.
    fn placed(&mut self, id: usize) {
        let Some(at) = self.at(id) else { return };
        let mut placed = self.surfaces[at].placed;
        if !layout::mostly_visible(&placed.rect, &self.displays) {
            let center = (placed.rect.left + placed.rect.width() / 2, placed.rect.top + placed.rect.height() / 2);
            if let Some(display) = layout::display_at(&self.displays, center) {
                placed.rect = layout::within(&placed.rect, &display.work);
            }
        }
        self.put(at, placed);
        let (left, top) = layout::saved_corner(&placed);
        let (scale, dip) = (placed.scale, |pixels: i32| f64::from(pixels) / placed.scale);
        let edit = match &self.surfaces[at].body {
            Body::Group(group) => Edit::GroupPlaced {
                id: group.group.id.clone(),
                left,
                top,
                width: dip(placed.rect.width()),
                height: dip(placed.rect.height()),
                scale,
            },
            Body::Widget(widget) => Edit::WidgetPlaced { kind: widget.widget.kind, left, top, scale },
        };
        self.edit(edit);
    }

    /// Puts a box back where it was before it was grabbed.
    fn cancel(&mut self) {
        let Some(press) = self.press.take() else { return };
        let _ = unsafe { ReleaseCapture() };
        if let (Doing::Move(..) | Doing::Resize(_), Some(at)) = (press.doing, self.at(press.id)) {
            self.put(at, press.start);
        }
    }

    fn left(&mut self, id: usize) {
        if let Some(surface) = self.surface(id)
            && let Some(group) = surface.group_mut()
            && group.hover.take().is_some()
        {
            surface.dirty = true;
        }
    }

    fn wheel(&mut self, id: usize, wparam: WPARAM) {
        let mut lines = 3_u32;
        let read = unsafe {
            SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some((&raw mut lines).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
        };
        let lines = if read.is_ok() { lines } else { 3 };
        let notches = -f32::from((wparam.0 >> 16) as i16) / 120.0;
        // "One screen at a time" is saved as the largest number.
        if lines > 100 { self.scroll(id, notches * 0.9, true) } else { self.scroll(id, notches * lines as f32 * 26.0, false) }
    }

    /// Scrolls by device-independent pixels, or by heights of the view.
    fn scroll(&mut self, id: usize, by: f32, pages: bool) {
        if let Some(grid) = self.at(id).and_then(|at| self.surfaces[at].grid()) {
            self.scroll_to(id, grid.scroll + if pages { by * grid.view().height() } else { by });
        }
    }

    fn scroll_to(&mut self, id: usize, to: f32) {
        let Some(at) = self.at(id) else { return };
        let Some(grid) = self.surfaces[at].grid() else { return };
        let to = grid.scrolled(to).scroll;
        if to != grid.scroll
            && let Some(group) = self.surfaces[at].group_mut()
        {
            group.scroll = to;
            self.surfaces[at].dirty = true;
            tip::hide();
        }
    }

    fn cursor(&self, id: usize) -> Option<PCWSTR> {
        let at = self.at(id).filter(|_| self.arranging())?;
        let surface = &self.surfaces[at];
        let mut pointer = POINT::default();
        unsafe {
            GetCursorPos(&mut pointer).ok()?;
            let _ = ScreenToClient(surface.window, &mut pointer);
        }
        let dip = |pixels: i32| (f64::from(pixels) / surface.placed.scale) as f32;
        if surface.group().is_none() {
            return Some(IDC_SIZEALL);
        }
        match self.hit(at, dip(pointer.x), dip(pointer.y)) {
            Hit::Edge(Edges { left, right, top, bottom }) => Some(match (left || right, top || bottom) {
                (true, true) if left == top => IDC_SIZENWSE,
                (true, true) => IDC_SIZENESW,
                (true, false) => IDC_SIZEWE,
                _ => IDC_SIZENS,
            }),
            Hit::Header | Hit::Empty => Some(IDC_SIZEALL),
            _ => None,
        }
    }

    // What the person does with groups

    fn open_item(&self, id: usize, index: usize) {
        if let Some(path) = self.at(id).and_then(|at| self.surfaces[at].group()?.path(index)) {
            (self.shared.stage.open)(path, false);
        }
    }

    fn drag_out(&mut self, id: usize, index: usize) {
        let Some(surface) = self.surface(id) else { return };
        let window = surface.window;
        let Some(group) = surface.group() else { return };
        let Some(path) = group.path(index) else { return };
        let later = Later::Drag { window, path: path.to_owned(), folder: group.group.folder.clone() };
        self.later.push(later);
        self.dragging = Some(id);
    }

    /// Rolls a group up or down; `None` for the other way round.
    fn roll(&mut self, id: usize, up: Option<bool>) {
        let Some(group) = self.surface(id).and_then(Surface::group_mut) else { return };
        let up = up.unwrap_or(!group.group.rolled_up);
        if up == group.group.rolled_up {
            return;
        }
        if up && group.spot.is_some() {
            group.spot = Some(Spot::Header);
        }
        let id = group.group.id.clone();
        self.edit(Edit::GroupRolled { id, up });
    }

    fn select(&mut self, id: usize, index: Option<usize>) {
        let Some(at) = self.at(id) else { return };
        let reveal = index.and_then(|index| self.surfaces[at].grid().map(|grid| grid.reveal(index)));
        if let Some(group) = self.surfaces[at].group_mut() {
            group.spot = Some(index.map_or(Spot::Header, Spot::Item));
        }
        self.surfaces[at].dirty = true;
        if let Some(to) = reveal {
            self.scroll_to(id, to);
        }
    }

    fn rename(&mut self, id: usize) {
        let Some(surface) = self.surface(id) else { return };
        let (window, placed) = (surface.window, surface.placed);
        let Some(group) = surface.group() else { return };
        let pixel = |dip: f64| (dip * placed.scale).round() as i32;
        let rect = Pixels::new(placed.rect.left + pixel(6.0), placed.rect.top + pixel(5.0), placed.rect.width() - pixel(12.0), pixel(24.0));
        let later = Later::Rename { id, window, title: group.group.title.clone(), rect, scale: placed.scale };
        self.later.push(later);
    }

    /// The name typed for a group.
    pub fn renamed(&mut self, id: usize, title: &str) {
        if let Some(group) = self.surface(id).and_then(|surface| surface.group()) {
            let id = group.group.id.clone();
            self.edit(Edit::GroupRenamed { id, title: title.to_owned() });
        }
    }

    fn menu(&self, id: usize, item: Option<usize>) -> Vec<Entry> {
        let group = self.at(id).and_then(|at| self.surfaces[at].group());
        let arrange = Some((Command::Arrange, "Move and resize groups and widgets", self.arranging()));
        match (group, item) {
            (Some(group), Some(_)) => {
                let mut entries = vec![Some((Command::Open, "Open", false)), Some((Command::Show, "Open file location", false))];
                if group.group.folder.is_none() {
                    entries.extend([None, Some((Command::Remove, "Remove from group", false))]);
                }
                entries
            }
            (Some(group), None) => {
                let mut entries = vec![];
                if group.group.folder.is_some() {
                    entries.extend([Some((Command::OpenFolder, "Open folder", false)), None]);
                }
                let roll = if group.group.rolled_up { "Roll down" } else { "Roll up" };
                entries.extend([Some((Command::Roll, roll, false)), Some((Command::Rename, "Rename", false)), None, arrange]);
                entries
            }
            (None, _) => vec![arrange],
        }
    }

    fn command(&mut self, id: usize, item: Option<usize>, command: Command) {
        let group = self.at(id).and_then(|at| self.surfaces[at].group());
        let path = group.zip(item).and_then(|(group, item)| group.path(item)).map(str::to_owned);
        match command {
            Command::Open => path.iter().for_each(|path| (self.shared.stage.open)(path, false)),
            Command::Show => path.iter().for_each(|path| (self.shared.stage.open)(path, true)),
            Command::Remove => self.remove(id, item),
            Command::Rename => self.rename(id),
            Command::Roll => self.roll(id, None),
            Command::OpenFolder => {
                group.and_then(|group| group.group.folder.as_deref()).into_iter().for_each(|folder| (self.shared.stage.open)(folder, false))
            }
            Command::Arrange => self.edit(Edit::Arrange(!self.arranging())),
        }
    }

    /// Takes an item out of a list. The file itself stays; items of a folder are left alone.
    fn remove(&mut self, id: usize, item: Option<usize>) {
        let Some(group) = self.at(id).and_then(|at| self.surfaces[at].group()).filter(|group| group.group.folder.is_none()) else { return };
        if let Some(path) = item.and_then(|item| group.path(item)) {
            let edit = Edit::ItemRemoved { id: group.group.id.clone(), path: path.to_owned() };
            self.edit(edit);
        }
    }

    fn context_menu(&mut self, id: usize, lparam: LPARAM) {
        let Some(at) = self.at(id) else { return };
        let surface = &self.surfaces[at];
        let (window, placed) = (surface.window, surface.placed);
        let mut place = POINT { x: parts(lparam).0, y: parts(lparam).1 };
        let selected = surface.group().and_then(Group::selected);
        let item = if lparam.0 as u32 == u32::MAX {
            // From the keyboard: under the item, or the header.
            let area = surface.grid().map_or(Area::new(8.0, 8.0, 0.0, 0.0), |grid| {
                selected.map_or(Area { left: 12.0, ..grid.header() }, |index| grid.cell(index).inset(12.0))
            });
            let pixel = |dip: f32| (f64::from(dip) * placed.scale) as i32;
            place = POINT {
                x: placed.rect.left + pixel(area.left),
                y: (placed.rect.top + pixel(area.bottom)).clamp(placed.rect.top, placed.rect.bottom),
            };
            selected
        } else {
            let dip = |pixels: i32| (f64::from(pixels) / placed.scale) as f32;
            match self.hit(at, dip(place.x - placed.rect.left), dip(place.y - placed.rect.top)) {
                Hit::Item(index) => Some(index),
                _ => None,
            }
        };
        self.later.push(Later::Menu { window, id, item, at: place });
    }

    fn right_pressed(&mut self, id: usize, lparam: LPARAM) {
        let Some(at) = self.at(id) else { return };
        let (x, y) = self.point(at, lparam);
        if let Hit::Item(index) = self.hit(at, x, y) {
            self.select(id, Some(index));
        }
    }

    // Keyboard

    fn focus_changed(&mut self, id: usize, focused: bool) {
        let keyboard = self.keyboard;
        let Some(surface) = self.surface(id) else { return };
        (surface.focused, surface.dirty) = (focused, true);
        if let Some(group) = surface.group_mut().filter(|group| focused && keyboard && group.spot.is_none()) {
            group.spot = Some(Spot::Header);
        }
        if !focused {
            tip::hide();
        }
    }

    /// `false` for a key that means nothing here.
    fn key(&mut self, id: usize, key: VIRTUAL_KEY) -> bool {
        let Some(at) = self.at(id) else { return false };
        if key == VK_ESCAPE && self.press.is_some() {
            self.cancel();
            return true;
        }
        let first = !std::mem::replace(&mut self.keyboard, true);
        if first {
            self.surfaces[at].dirty = true;
        }
        if key == VK_TAB {
            let count = self.surfaces.len();
            let next = (at + if held(VK_SHIFT) { count - 1 } else { 1 }) % count;
            self.later.push(Later::Focus(self.surfaces[next].window));
            return true;
        }
        let step = match key {
            VK_LEFT => Some(Step::Left),
            VK_RIGHT => Some(Step::Right),
            VK_UP => Some(Step::Up),
            VK_DOWN => Some(Step::Down),
            VK_PRIOR => Some(Step::PageUp),
            VK_NEXT => Some(Step::PageDown),
            VK_HOME => Some(Step::First),
            VK_END => Some(Step::Last),
            _ => None,
        };
        if self.arranging()
            && let Some(step @ (Step::Left | Step::Right | Step::Up | Step::Down)) = step
        {
            self.nudge(at, step);
            return true;
        }
        let Some(group) = self.surfaces[at].group() else { return false };
        let (selected, rolled) = (group.selected(), group.group.rolled_up);
        match key {
            VK_SPACE if group.typing(Instant::now()) => return false,
            VK_RETURN | VK_SPACE => match selected {
                Some(index) => self.open_item(id, index),
                None => self.roll(id, None),
            },
            VK_F2 => self.rename(id),
            VK_DELETE => self.remove(id, selected),
            _ => {
                let Some(step) = step else { return false };
                if !rolled && let Some(grid) = self.surfaces[at].grid() {
                    self.select(id, grid.step(selected, step));
                }
            }
        }
        true
    }

    /// Moves a box by the arrow keys, or resizes it while Shift is held. Ctrl makes the steps small.
    fn nudge(&mut self, at: usize, step: Step) {
        let placed = self.surfaces[at].placed;
        let by = (if held(VK_CONTROL) { 1.0 } else { 8.0 } * placed.scale).round() as i32;
        let (dx, dy) = match step {
            Step::Left => (-by, 0),
            Step::Right => (by, 0),
            Step::Up => (0, -by),
            _ => (0, by),
        };
        let rect = if held(VK_SHIFT) {
            if self.surfaces[at].group().is_none() {
                return;
            }
            let edges = Edges { right: true, bottom: true, ..Edges::default() };
            self.resized(at, layout::resize(&placed.rect, edges, (dx, dy), placed.scale), edges, placed.scale)
        } else {
            let rect = placed.rect.at(placed.rect.left + dx, placed.rect.top + dy);
            // Never out of sight, where the keys could not be followed.
            if layout::mostly_visible(&rect, &self.displays) { rect } else { return }
        };
        let id = self.surfaces[at].id;
        self.put(at, Placed { rect, ..placed });
        self.placed(id);
    }

    fn letter(&mut self, id: usize, letter: char) {
        if letter.is_control() || self.arranging() {
            return;
        }
        let Some(group) = self.surface(id).and_then(Surface::group_mut).filter(|group| !group.group.rolled_up) else { return };
        let now = Instant::now();
        if letter == ' ' && !group.typing(now) {
            return;
        }
        if let Some(index) = group.typed(letter, now) {
            self.select(id, Some(index));
        }
    }

    // Assistive tools

    fn describe(&mut self, id: usize) -> Option<access::Shared> {
        let surface = self.surface(id)?;
        surface.watched = true;
        access::update(&surface.tree, surface.tree());
        Some(surface.tree.clone())
    }

    fn asked(&mut self, id: usize, ask: Ask, key: i32) {
        let Some(surface) = self.surface(id) else { return };
        let window = surface.window;
        let Some(group) = surface.group() else { return };
        // Gone since it was asked about.
        let Some(index) = (if key == access::HEADER_KEY { Some(None) } else { group.index_of(key).map(Some) }) else { return };
        match (ask, index) {
            (Ask::Focus, _) => {
                self.keyboard = true;
                self.select(id, index);
                self.later.push(Later::Focus(window));
            }
            (Ask::Press, Some(index)) => self.open_item(id, index),
            (Ask::Press, None) => self.roll(id, None),
            (Ask::RollUp, _) => self.roll(id, Some(true)),
            (Ask::RollDown, _) => self.roll(id, Some(false)),
            (Ask::Reveal, _) => {
                let to = index.and_then(|index| Some(self.surfaces[self.at(id)?].grid()?.reveal(index)));
                if let Some(to) = to {
                    self.scroll_to(id, to);
                }
            }
        }
    }

    // Dropping

    /// Whether files can be dropped on a group and where they go.
    pub fn accepts(&self, id: usize) -> Option<drop::Into> {
        let group = self.at(id).and_then(|at| self.surfaces[at].group())?;
        match &group.group.folder {
            // Its own items are already there.
            Some(_) if self.dragging == Some(id) => None,
            Some(folder) => Some(drop::Into::Folder(folder.clone())),
            None => Some(drop::Into::List),
        }
    }

    pub fn dropping(&mut self, id: usize, over: bool) {
        if let Some(surface) = self.surface(id)
            && let Some(group) = surface.group_mut().filter(|group| group.dropping != over)
        {
            group.dropping = over;
            surface.dirty = true;
        }
    }

    pub fn dropped(&mut self, id: usize, paths: Vec<String>) {
        if let Some(group) = self.surface(id).and_then(|surface| surface.group()) {
            let id = group.group.id.clone();
            self.edit(Edit::ItemsAdded { id, paths });
        }
    }

    /// The path of the item under the pointer.
    pub fn tip(&self, window: HWND) -> Option<String> {
        let group = self.surfaces.iter().find(|surface| surface.window == window)?.group()?;
        let Some(Hit::Item(index)) = group.hover.filter(|_| self.press.is_none()) else { return None };
        group.path(index).map(str::to_owned)
    }

    #[cfg(test)]
    pub fn shown(&self) -> Vec<usize> {
        let count =
            |id: &str| self.surfaces.iter().filter_map(Surface::group).find(|group| group.group.id == id).map(|group| group.tiles.len());
        self.settings.groups.iter().map(|group| count(&group.id).unwrap_or(usize::MAX)).collect()
    }

    // Everyone's news

    fn news(&mut self, message: u32, wparam: WPARAM) {
        let soon = Instant::now() + self.shared.stage.settle;
        match message {
            WM_DISPLAYCHANGE | WM_DPICHANGED => self.settle = Some(soon),
            WM_SETTINGCHANGE => {
                self.settle = Some(soon);
                // The person may have chosen another way to write times and numbers.
                self.show_faces();
            }
            WM_TIMECHANGE => {
                self.show_faces();
                self.schedule();
            }
            WM_SYSCOLORCHANGE => {
                self.palette = Palette::new(&self.look);
                self.surfaces.iter_mut().for_each(|surface| surface.dirty = true);
            }
            // Something was plugged in or out.
            WM_DEVICECHANGE if wparam.0 == 7 || wparam.0 == 0x8000 => self.devices = Some(soon),
            _ if message == screen::explorer_started() => self.settle = Some(soon),
            _ => {}
        }
    }

    fn edit_colors(&self, dc: HDC) -> LRESULT {
        let solid = |color: Color| {
            let part = |value: f32| (value * 255.0).round() as u32;
            COLORREF(part(color.r) | part(color.g) << 8 | part(color.b) << 16)
        };
        unsafe {
            SetTextColor(dc, solid(self.palette.text));
            SetBkColor(dc, solid(self.palette.fill));
            SetDCBrushColor(dc, solid(self.palette.fill));
            LRESULT(GetStockObject(DC_BRUSH).0 as isize)
        }
    }
}

/// Whether a key is held.
fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

/// The point in a mouse message.
fn parts(lparam: LPARAM) -> (i32, i32) {
    (i32::from(lparam.0 as i16), i32::from((lparam.0 >> 16) as i16))
}

/// Draws in memory and hands the picture to a see-through window, at its place and in its size.
fn present(canvas: &ID2D1DCRenderTarget, window: HWND, placed: &Placed, draw: impl FnOnce(&ID2D1RenderTarget) -> Result<()>) -> Result<()> {
    let rect = placed.rect;
    let (width, height) = (rect.width().max(1), rect.height().max(1));
    let about = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let memory = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let picture = match CreateDIBSection(Some(memory), &about, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(picture) => picture,
            Err(error) => {
                let _ = DeleteDC(memory);
                return Err(error);
            }
        };
        let before = SelectObject(memory, picture.into());
        let drawn = (|| {
            canvas.BindDC(memory, &RECT { left: 0, top: 0, right: width, bottom: height })?;
            let dpi = 96.0 * placed.scale as f32;
            canvas.SetDpi(dpi, dpi);
            draw(canvas)?;
            let blend =
                BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let (place, size, corner) = (POINT { x: rect.left, y: rect.top }, SIZE { cx: width, cy: height }, POINT::default());
            UpdateLayeredWindow(window, None, Some(&place), Some(&size), Some(memory), Some(&corner), COLORREF(0), Some(&blend), ULW_ALPHA)
        })();
        SelectObject(memory, before);
        let _ = DeleteObject(picture.into());
        let _ = DeleteDC(memory);
        drawn
    }
}

unsafe extern "system" fn box_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        let id = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as usize;
        if id == 0 { None } else { handle(window, id, message, wparam, lparam) }
    }));
    handled.ok().flatten().unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

/// The window to put a box under so that it comes right above the desktop window that owns it, also while Windows has
/// brought that one forward to show the desktop. `None` when only other boxes are in between.
fn above_desktop(window: HWND) -> Option<HWND> {
    unsafe {
        let Some(desktop) = GetWindow(window, GW_OWNER).ok().filter(|owner| !owner.is_invalid()) else { return Some(HWND_BOTTOM) };
        // Upwards from the desktop. Bounded: windows come and go meanwhile.
        let mut next = desktop;
        for _ in 0..1000 {
            let Ok(above) = GetWindow(next, GW_HWNDPREV) else { return Some(HWND_TOP) };
            if above == window {
                return None;
            }
            if IsWindowVisible(above).as_bool() && screen::class_name(above) != BOX_NAME {
                // Placed under an always-on-top window, a box could become one itself.
                let topmost = GetWindowLongPtrW(above, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
                return Some(if topmost { HWND_TOP } else { above });
            }
            next = above;
        }
    }
    Some(HWND_BOTTOM)
}

/// `None` leaves a message to Windows.
fn handle(window: HWND, id: usize, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    const DONE: Option<LRESULT> = Some(LRESULT(0));
    match message {
        WM_WINDOWPOSCHANGING => {
            // SAFETY: Windows passes a WINDOWPOS that is ours to change.
            let position = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            // Whatever wants to raise it: a box stays right above the desktop, under every other window.
            match above_desktop(window) {
                Some(after) => {
                    position.hwndInsertAfter = after;
                    position.flags &= !SWP_NOZORDER;
                }
                None => position.flags |= SWP_NOZORDER,
            }
            None
        }
        // Alt+F4 on the desktop is for shutting down, not for closing a group.
        WM_CLOSE => DONE,
        WM_DESTROY => {
            must(move |desk| desk.lost(id));
            None
        }
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
            None
        }
        WM_MOUSEACTIVATE => Some(LRESULT(MA_ACTIVATE as isize)),
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            let tree = with(|desk| desk.describe(id)).flatten()?;
            Some(access::answer(&tree, window, wparam, lparam))
        }
        access::ASK => {
            if let Some(ask) = Ask::read(wparam) {
                must(move |desk| desk.asked(id, ask, lparam.0 as i32));
            }
            DONE
        }
        WM_SETCURSOR if lparam.0 as u16 == 1 => {
            let cursor = with(|desk| desk.cursor(id)).flatten()?;
            unsafe { SetCursor(LoadCursorW(None, cursor).ok()) };
            Some(LRESULT(1))
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            act(|desk| desk.pressed(id, lparam, message == WM_LBUTTONDBLCLK));
            DONE
        }
        WM_MOUSEMOVE => {
            act(|desk| desk.pointer_moved(id, lparam));
            DONE
        }
        WM_LBUTTONUP => {
            act(|desk| desk.released(id, lparam));
            DONE
        }
        WM_RBUTTONDOWN => {
            act(|desk| desk.right_pressed(id, lparam));
            None
        }
        WM_CONTEXTMENU => {
            act(|desk| desk.context_menu(id, lparam));
            DONE
        }
        WM_CAPTURECHANGED => {
            act(Desk::cancel);
            DONE
        }
        WM_MOUSELEAVE => {
            act(|desk| desk.left(id));
            DONE
        }
        WM_MOUSEWHEEL => {
            act(|desk| desk.wheel(id, wparam));
            DONE
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            act(|desk| desk.focus_changed(id, message == WM_SETFOCUS));
            DONE
        }
        WM_GETDLGCODE => None,
        WM_KEYDOWN | WM_SYSKEYDOWN if message == WM_KEYDOWN || wparam.0 as u16 != VK_MENU.0 => {
            let mut used = false;
            if message == WM_KEYDOWN {
                act(|desk| used = desk.key(id, VIRTUAL_KEY(wparam.0 as u16)));
            }
            if used { DONE } else { None }
        }
        WM_CHAR => {
            if let Some(letter) = char::from_u32(wparam.0 as u32) {
                act(|desk| desk.letter(id, letter));
            }
            DONE
        }
        WM_NOTIFY => tip::notified(window, lparam),
        WM_CTLCOLOREDIT => with(|desk| desk.edit_colors(HDC(wparam.0 as *mut _))),
        WM_DPICHANGED => {
            // Boxes follow the display they are on by themselves.
            must(move |desk| desk.news(message, wparam));
            DONE
        }
        _ => None,
    }
}

unsafe extern "system" fn events_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        if unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } == 0 {
            return None;
        }
        match message {
            WAKE => must(Desk::open_mail),
            WM_TIMER if wparam.0 == TIMER => act(Desk::tick),
            _ => {
                let news = [WM_DISPLAYCHANGE, WM_SETTINGCHANGE, WM_TIMECHANGE, WM_SYSCOLORCHANGE, WM_DEVICECHANGE];
                if news.contains(&message) || message == screen::explorer_started() {
                    must(move |desk| desk.news(message, wparam));
                }
                return None;
            }
        }
        Some(LRESULT(0))
    }));
    handled.ok().flatten().unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

//! Picking from the screen: an area for the text extractor, or one pixel for the color picker.
//!
//! A frozen picture of every monitor covers it while the person picks, on a thread of its own. The pictures always go away
//! again: with Esc, a right click, another window coming to the front, a change of the monitors, two minutes without input,
//! or the end of the thread.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{BeginPaint, BitBlt, EndPaint, InvalidateRect, PAINTSTRUCT, SRCCOPY, UpdateWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, HWND_TOPMOST, IDC_CROSS, LoadCursorW, MSG, PM_NOREMOVE, PeekMessageW, PostQuitMessage, PostThreadMessageW,
    RegisterClassExW, SW_SHOWNA, SWP_NOACTIVATE, SetCursorPos, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, WM_APP,
    WM_CAPTURECHANGED, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_QUIT, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::paint::Painter;
use crate::picker_view::{Hint, View, draw_area, draw_color, magnifier};
use crate::screen::{self, Monitor, Picture, Surface};
use crate::zones::Area;

const CLASS: PCWSTR = w!("SoltexScreenPicker");
/// Thread message: take what the pointer is on, as a click does.
const ACCEPT: u32 = WM_APP;
const CHECK_EVERY: u32 = 100;
const LONGEST_IDLE: Duration = Duration::from_secs(120);
/// A drag shorter than this on either side is a slip, not an area.
const SMALLEST: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An area to read text from.
    Area,
    /// The color of a pixel.
    Color,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Picked {
    Area(Picture),
    Color(u32),
}

/// What a message leads to.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Stay,
    Finish(Option<Picked>),
}

/// The area between two corners, both kept on `screen`.
fn between(screen: Area, a: (i32, i32), b: (i32, i32)) -> Area {
    let x = |x: i32| x.clamp(screen.x, screen.x + screen.width);
    let y = |y: i32| y.clamp(screen.y, screen.y + screen.height);
    let (left, right) = (x(a.0).min(x(b.0)), x(a.0).max(x(b.0)));
    let (top, bottom) = (y(a.1).min(y(b.1)), y(a.1).max(y(b.1)));
    Area { x: left, y: top, width: right - left, height: bottom - top }
}

/// One monitor under its picture.
struct Face {
    window: HWND,
    monitor: Monitor,
    picture: Picture,
    surface: Surface,
    hint: Option<Hint>,
    /// What is drawn over the picture now, in the monitor's own pixels.
    chosen: Option<Area>,
    hinted: bool,
    pointer: Option<(i32, i32)>,
}

impl Face {
    fn new(painter: &Painter, kind: Kind, monitor: Monitor, picture: Picture) -> Option<Self> {
        let surface = Surface::new(picture.width, picture.height)?;
        let hint = match kind {
            Kind::Area => Some(Hint::new(painter, "Drag over the text to copy", "Esc cancels", picture.width, monitor.scale).ok()?),
            Kind::Color => None,
        };
        Some(Self { window: HWND::default(), monitor, picture, surface, hint, chosen: None, hinted: false, pointer: None })
    }

    fn local(&self, area: Area) -> Area {
        Area { x: area.x - self.monitor.area.x, y: area.y - self.monitor.area.y, ..area }
    }

    /// Draws `clip` again and has Windows show it.
    fn draw(&mut self, painter: &Painter, kind: Kind, accent: u32, clip: Area) -> windows::core::Result<()> {
        let view = View { painter, picture: &self.picture, scale: self.monitor.scale, accent };
        match kind {
            Kind::Area => draw_area(&view, &mut self.surface, clip, self.chosen, self.hint.as_ref().filter(|_| self.hinted))?,
            Kind::Color => draw_color(&view, &mut self.surface, clip, self.pointer)?,
        }
        if !self.window.is_invalid() {
            let changed = RECT { left: clip.x, top: clip.y, right: clip.x + clip.width, bottom: clip.y + clip.height };
            unsafe {
                let _ = InvalidateRect(Some(self.window), Some(&changed), false);
            }
        }
        Ok(())
    }
}

/// What the person is doing. All positions are in the pixels of the whole desktop.
struct Session {
    kind: Kind,
    accent: u32,
    painter: Painter,
    faces: Vec<Face>,
    pointer: (i32, i32),
    /// The monitor and corner a drag began at.
    start: Option<(usize, (i32, i32))>,
    /// The pictures have been in front, so another window there means the person left.
    was_in_front: bool,
    last_input: Instant,
    over: bool,
    result: Option<Picked>,
}

impl Session {
    fn new(kind: Kind, accent: u32, pointer: (i32, i32), screens: Vec<(Monitor, Picture)>) -> Option<Self> {
        let painter = Painter::new().ok()?;
        let faces =
            screens.into_iter().map(|(monitor, picture)| Face::new(&painter, kind, monitor, picture)).collect::<Option<Vec<_>>>()?;
        let mut session = Self {
            kind,
            accent,
            painter,
            faces,
            pointer,
            start: None,
            was_in_front: false,
            last_input: Instant::now(),
            over: false,
            result: None,
        };
        session.update(true).ok()?;
        (!session.faces.is_empty()).then_some(session)
    }

    fn face_at(&self, (x, y): (i32, i32)) -> Option<usize> {
        self.faces.iter().position(|face| face.monitor.area.contains(x, y))
    }

    fn chosen(&self) -> Option<(usize, Area)> {
        let (face, corner) = self.start?;
        Some((face, between(self.faces.get(face)?.monitor.area, corner, self.pointer)))
    }

    /// Draws what changed since the last time, or everything.
    fn update(&mut self, all: bool) -> windows::core::Result<()> {
        let (chosen, under) = (self.chosen(), self.face_at(self.pointer));
        for (index, face) in self.faces.iter_mut().enumerate() {
            let mut changed =
                if all { Area { x: 0, y: 0, width: face.picture.width, height: face.picture.height } } else { Area::default() };
            match self.kind {
                Kind::Area => {
                    let line = face.monitor.scale.ceil() as i32;
                    let now = chosen.filter(|(on, _)| *on == index).map(|(_, area)| face.local(area));
                    if now != face.chosen {
                        for area in [face.chosen, now].into_iter().flatten() {
                            changed = changed.union(area.grown(line));
                        }
                        face.chosen = now;
                    }
                    // The words make room for the pointer and for a drag.
                    let words = face.hint.as_ref().map(|hint| hint.area.outside()).unwrap_or_default();
                    let pointer = (self.pointer.0 - face.monitor.area.x, self.pointer.1 - face.monitor.area.y);
                    let hinted = chosen.is_none() && !words.grown((24.0 * face.monitor.scale) as i32).contains(pointer.0, pointer.1);
                    if hinted != face.hinted {
                        changed = changed.union(words);
                        face.hinted = hinted;
                    }
                }
                Kind::Color => {
                    let now = (under == Some(index)).then(|| (self.pointer.0 - face.monitor.area.x, self.pointer.1 - face.monitor.area.y));
                    if now != face.pointer {
                        let screen = (face.picture.width, face.picture.height);
                        for at in [face.pointer, now].into_iter().flatten() {
                            changed = changed.union(magnifier(at, screen, face.monitor.scale).outside());
                        }
                        face.pointer = now;
                    }
                }
            }
            if changed != Area::default() {
                face.draw(&self.painter, self.kind, self.accent, changed)?;
            }
        }
        Ok(())
    }

    fn moved(&mut self, to: (i32, i32)) -> Next {
        self.last_input = Instant::now();
        self.pointer = to;
        // Pictures that can't be drawn any more must not stay in the way.
        if self.update(false).is_ok() { Next::Stay } else { Next::Finish(None) }
    }

    fn pressed(&mut self, at: (i32, i32)) -> Next {
        if self.kind == Kind::Area {
            self.start = self.face_at(at).map(|face| (face, at));
        }
        self.moved(at)
    }

    /// Both pickers act when the button comes up, so its release never reaches the window below.
    fn released(&mut self, at: (i32, i32)) -> Next {
        self.pointer = at;
        match self.kind {
            Kind::Color => self.accept(),
            Kind::Area => {
                let chosen = self.chosen();
                self.start = None;
                match chosen {
                    Some((face, area)) if area.width >= SMALLEST && area.height >= SMALLEST => {
                        let face = &self.faces[face];
                        Next::Finish(Some(Picked::Area(face.picture.crop(face.local(area)))))
                    }
                    _ => self.moved(at),
                }
            }
        }
    }

    /// Takes the color under the pointer. An area has to be dragged.
    fn accept(&self) -> Next {
        let color = self.face_at(self.pointer).filter(|_| self.kind == Kind::Color).and_then(|index| {
            let face = &self.faces[index];
            face.picture.at(self.pointer.0 - face.monitor.area.x, self.pointer.1 - face.monitor.area.y)
        });
        color.map_or(Next::Stay, |color| Next::Finish(Some(Picked::Color(color))))
    }

    /// Looks for reasons to stop that no message brings. `in_front`: one of the pictures has the focus.
    fn check(&mut self, escape: bool, in_front: bool, idle: Duration) -> Next {
        let left = self.was_in_front && !in_front;
        self.was_in_front |= in_front;
        if escape || left || idle >= LONGEST_IDLE { Next::Finish(None) } else { Next::Stay }
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// The monitors as they are now.
fn take_pictures() -> Vec<(Monitor, Picture)> {
    screen::monitors().into_iter().filter_map(|monitor| Some((monitor, screen::capture(monitor.area)?))).collect()
}

fn pointer() -> (i32, i32) {
    let mut point = Default::default();
    let known = unsafe { GetCursorPos(&mut point) }.is_ok();
    if known { (point.x, point.y) } else { (0, 0) }
}

/// Takes the pictures away however picking ends.
struct Windows(Vec<HWND>);

impl Drop for Windows {
    fn drop(&mut self) {
        // The session goes first: closing a window sends messages that must find nothing to do.
        SESSION.with(|session| session.try_borrow_mut().map(|mut session| session.take())).ok();
        for window in self.0.drain(..) {
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
    }
}

/// Creates a window on each monitor. They are hidden from view until all are painted.
fn open(session: Session) -> Option<Windows> {
    let mut windows = Windows(Vec::new());
    let areas: Vec<Area> = session.faces.iter().map(|face| face.monitor.area).collect();
    SESSION.set(Some(session));
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(on_message),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class); // fails harmlessly when it is registered already
        for (index, area) in areas.into_iter().enumerate() {
            let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            let (x, y, width, height) = (area.x, area.y, area.width, area.height);
            let window =
                CreateWindowExW(style, CLASS, w!("Soltex"), WS_POPUP, x, y, width, height, None, None, Some(module.into()), None).ok()?;
            windows.0.push(window);
            SESSION.with_borrow_mut(|session| {
                if let Some(session) = session {
                    session.faces[index].window = window;
                }
            });
            cloak(window, true);
            let _ = ShowWindow(window, SW_SHOWNA);
            // Again, now that Windows knows the monitor: a window made for another scale may have been resized.
            let _ = SetWindowPos(window, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE);
            let _ = UpdateWindow(window);
        }
        for window in &windows.0 {
            cloak(*window, false);
        }
    }
    Some(windows)
}

fn cloak(window: HWND, on: bool) {
    let on = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(window, DWMWA_CLOAK, (&raw const on).cast(), size_of::<BOOL>() as u32);
    }
}

/// Lets the person pick. `Err` when the screen can't be shown for picking.
fn pick(kind: Kind, accent: u32, stop: &AtomicBool) -> Result<Option<Picked>, &'static str> {
    const FAILED: &str = "The screen could not be read.";
    let at = pointer();
    let session = Session::new(kind, accent, at, take_pictures()).ok_or(FAILED)?;
    let front = session.face_at(at).unwrap_or(0);
    let windows = open(session).ok_or(FAILED)?;
    unsafe {
        if SetTimer(Some(windows.0[front]), 1, CHECK_EVERY, None) == 0 {
            return Err(FAILED); // without it nothing would notice Esc over a window that has no focus
        }
        let _ = SetForegroundWindow(windows.0[front]);
        // Forgets an Esc from before: from here on, one that was pressed at all counts.
        GetAsyncKeyState(i32::from(VK_ESCAPE.0));
        let mut message = MSG::default();
        while !stop.load(Ordering::Acquire) && GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.hwnd.is_invalid() && message.message == ACCEPT {
                with_session(|session| session.accept());
            } else {
                DispatchMessageW(&message);
            }
        }
    }
    let picked = SESSION.with_borrow_mut(|session| session.as_mut().and_then(|session| session.result.take()));
    drop(windows);
    Ok(picked)
}

/// Runs `change` on this thread's session. A panic or a result ends the picking.
fn with_session(change: impl FnOnce(&mut Session) -> Next) {
    let next = catch_unwind(AssertUnwindSafe(|| {
        SESSION.with(|cell| {
            let Ok(mut cell) = cell.try_borrow_mut() else { return Next::Stay };
            // Messages still waiting when it ended must not change the result.
            let Some(session) = cell.as_mut().filter(|session| !session.over) else { return Next::Stay };
            match change(session) {
                Next::Finish(picked) => {
                    (session.over, session.result) = (true, picked);
                    Next::Finish(None)
                }
                Next::Stay => Next::Stay,
            }
        })
    }));
    if !matches!(next, Ok(Next::Stay)) {
        unsafe { PostQuitMessage(0) };
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    // The pointer of a mouse message, in the pixels of the whole desktop. A captured pointer may be left of the window.
    let at = || {
        let (x, y) = (i32::from(long.0 as i16), i32::from((long.0 >> 16) as i16));
        SESSION.with(|session| {
            let origin = session.try_borrow().ok().and_then(|session| {
                let face = session.as_ref()?.faces.iter().find(|face| face.window == window)?;
                Some((face.monitor.area.x, face.monitor.area.y))
            });
            origin.map_or((x, y), |origin| (origin.0 + x, origin.1 + y))
        })
    };
    match message {
        WM_PAINT => {
            let _ = catch_unwind(|| paint(window));
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_DPICHANGED => {} // the windows are already as large as their monitors
        WM_MOUSEMOVE => {
            let at = at();
            with_session(|session| session.moved(at));
        }
        WM_LBUTTONDOWN => {
            let at = at();
            with_session(|session| session.pressed(at));
            unsafe { SetCapture(window) };
        }
        WM_LBUTTONUP => {
            let at = at();
            with_session(|session| session.released(at));
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        WM_CAPTURECHANGED => with_session(|session| {
            session.start = None;
            session.moved(session.pointer)
        }),
        WM_RBUTTONUP | WM_CLOSE | WM_DISPLAYCHANGE | WM_ENDSESSION => with_session(|_| Next::Finish(None)),
        WM_KEYDOWN => on_key(VIRTUAL_KEY(wide.0 as u16)),
        WM_TIMER => {
            let (escape, in_front) = unsafe {
                (
                    GetAsyncKeyState(i32::from(VK_ESCAPE.0)) != 0,
                    GetWindowThreadProcessId(GetForegroundWindow(), None) == GetCurrentThreadId(),
                )
            };
            with_session(|session| session.check(escape, in_front, session.last_input.elapsed()));
        }
        _ => return unsafe { DefWindowProcW(window, message, wide, long) },
    }
    LRESULT(0)
}

fn on_key(key: VIRTUAL_KEY) {
    let step = match key {
        VK_LEFT => (-1, 0),
        VK_RIGHT => (1, 0),
        VK_UP => (0, -1),
        VK_DOWN => (0, 1),
        _ => (0, 0),
    };
    let mut to = None;
    with_session(|session| match key {
        VK_ESCAPE => Next::Finish(None),
        VK_RETURN => session.accept(),
        _ => {
            to = (session.kind == Kind::Color && step != (0, 0)).then_some((session.pointer.0 + step.0, session.pointer.1 + step.1));
            Next::Stay
        }
    });
    // The arrow keys move the pointer by one pixel; the move comes back as a message.
    if let Some((x, y)) = to {
        unsafe {
            let _ = SetCursorPos(x, y);
        }
    }
}

fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    unsafe {
        let dc = BeginPaint(window, &mut paint);
        SESSION.with(|session| {
            let Ok(session) = session.try_borrow() else { return };
            let Some(face) = session.as_ref().and_then(|session| session.faces.iter().find(|face| face.window == window)) else { return };
            let RECT { left, top, right, bottom } = paint.rcPaint;
            let _ = BitBlt(dc, left, top, right - left, bottom - top, Some(face.surface.dc()), left, top, SRCCOPY);
        });
        let _ = EndPaint(window, &paint);
    }
}

/// Picking that is going on. Dropping it takes the pictures away.
pub(crate) struct Picker {
    pub kind: Kind,
    thread: u32,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Picker {
    /// `done` gets what was picked, or why nothing could be, on the picker's thread once the pictures are gone. It isn't
    /// called when the person cancels.
    pub fn start(kind: Kind, accent: u32, done: impl FnOnce(Result<Picked, &'static str>) + Send + 'static) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let theirs = stop.clone();
        let (ready, started) = mpsc::channel();
        let run = move || {
            screen::per_monitor();
            unsafe {
                // Creates the message queue, so the messages below arrive from the start.
                let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
                let _ = ready.send(GetCurrentThreadId());
            }
            let picked = catch_unwind(AssertUnwindSafe(|| pick(kind, accent, &theirs))).unwrap_or(Err("Picking from the screen failed."));
            if let Some(result) = picked.transpose() {
                let _ = catch_unwind(AssertUnwindSafe(|| done(result)));
            }
        };
        let join = std::thread::Builder::new().name("Screen picker".into()).spawn(run).ok()?;
        let thread = started.recv().ok()?;
        Some(Self { kind, thread, stop, join: Some(join) })
    }

    pub fn is_over(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Takes what the pointer is on, as a click does.
    pub fn accept(&self) {
        self.post(ACCEPT);
    }

    fn post(&self, message: u32) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.post(WM_QUIT);
        if let Some(thread) = self.join.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::DEFAULT_ACCENT;
    use crate::testing::on_hidden_desktop;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow, SendMessageW};

    /// A small monitor at the origin and a larger one with another scale to its left, each pixel with its own color.
    fn screens() -> Vec<(Monitor, Picture)> {
        let screen = |x, y, width, height, scale, tint: u32| {
            let pixels = (0..height).flat_map(|y| (0..width).map(move |x| tint | (y as u32) << 8 | (x as u32 & 0xFF))).collect();
            (Monitor { area: Area { x, y, width, height }, scale }, Picture { width, height, pixels })
        };
        vec![screen(0, 0, 400, 250, 1.0, 0xFF10_0000), screen(-600, -20, 600, 255, 1.5, 0xFF20_0000)]
    }

    fn session(kind: Kind) -> Session {
        Session::new(kind, DEFAULT_ACCENT, (10, 100), screens()).unwrap()
    }

    #[test]
    fn a_drag_picks_an_area_of_one_screen() {
        let mut session = session(Kind::Area);
        assert_eq!(session.pressed((50, 60)), Next::Stay);
        assert_eq!(session.moved((70, 90)), Next::Stay);
        assert_eq!(session.faces[0].chosen, Some(Area { x: 50, y: 60, width: 20, height: 30 }));
        // Past the edge, the area ends with the screen it began on.
        let Next::Finish(Some(Picked::Area(picture))) = session.released((-200, 90)) else { panic!() };
        assert_eq!((picture.width, picture.height, picture.at(0, 0)), (50, 30, Some(0x10_3C00)));

        // On the other screen, dragged up and to the left.
        session.pressed((-100, 100));
        let Next::Finish(Some(Picked::Area(picture))) = session.released((-110, 80)) else { panic!() };
        assert_eq!((picture.width, picture.height, picture.at(0, 0)), (10, 20, Some(0x20_6400 | (490 & 0xFF))));
    }

    #[test]
    fn a_slip_is_no_area() {
        let mut session = session(Kind::Area);
        for to in [(50, 60), (53, 200), (200, 63)] {
            session.pressed((50, 60));
            assert_eq!(session.released(to), Next::Stay);
            assert!(session.start.is_none() && session.faces[0].chosen.is_none(), "picking goes on");
        }
        assert_eq!(session.released((90, 90)), Next::Stay, "a release without a press");
        assert_eq!(session.accept(), Next::Stay);
        assert_eq!(session.pressed((5000, 5000)), Next::Stay);
        assert!(session.start.is_none());
    }

    #[test]
    fn the_words_make_room() {
        let mut session = session(Kind::Area);
        assert!(session.faces.iter().all(|face| face.hinted));
        session.moved((200, 40));
        assert!(!session.faces[0].hinted && session.faces[1].hinted);
        session.moved((200, 200));
        assert!(session.faces[0].hinted);
        session.pressed((200, 200));
        assert!(session.faces.iter().all(|face| !face.hinted));
        // Redrawn piece by piece, everything ends up as it was at the start.
        let start = Session::new(Kind::Area, DEFAULT_ACCENT, (10, 100), screens()).unwrap();
        session.moved((390, 240));
        session.released((200, 200));
        for (now, then) in session.faces.iter().zip(&start.faces) {
            assert!(now.surface.pixels() == then.surface.pixels());
        }
    }

    #[test]
    fn a_click_picks_a_color() {
        let mut session = session(Kind::Color);
        assert_eq!(session.pressed((7, 9)), Next::Stay);
        assert_eq!(session.released((7, 9)), Next::Finish(Some(Picked::Color(0x10_0907))));
        session.moved((-600, -20));
        assert!(session.faces[0].pointer.is_none() && session.faces[1].pointer == Some((0, 0)));
        assert_eq!(session.accept(), Next::Finish(Some(Picked::Color(0x20_0000))));
        session.moved((9000, 0));
        assert_eq!(session.accept(), Next::Stay, "between the screens there is nothing to pick");
    }

    #[test]
    fn it_ends_by_itself() {
        let mut session = session(Kind::Area);
        let moment = Duration::from_secs(1);
        assert_eq!(session.check(false, false, moment), Next::Stay, "Windows may not give it the focus");
        assert_eq!(session.check(false, true, moment), Next::Stay);
        assert_eq!(session.check(false, false, moment), Next::Finish(None), "another window came to the front");
        session.was_in_front = false;
        assert_eq!(session.check(true, true, moment), Next::Finish(None));
        assert_eq!(session.check(false, true, LONGEST_IDLE), Next::Finish(None));
        assert!(Session::new(Kind::Area, 0, (0, 0), Vec::new()).is_none());
    }

    fn mouse(x: i32, y: i32) -> Option<LPARAM> {
        Some(LPARAM(((y as u16 as isize) << 16) | x as u16 as isize))
    }

    /// The windows on a desktop nobody sees, driven by messages of their own.
    #[test]
    fn real_windows_pick_and_go_away() {
        on_hidden_desktop(|| {
            let windows = open(session(Kind::Area)).unwrap();
            let handles = windows.0.clone();
            let mut place = RECT::default();
            unsafe {
                GetWindowRect(handles[1], &mut place).unwrap();
                assert_eq!(Area::from(place), Area { x: -600, y: -20, width: 600, height: 255 });
                SendMessageW(handles[1], WM_PAINT, None, None);
                SendMessageW(handles[1], WM_LBUTTONDOWN, None, mouse(100, 50));
                SendMessageW(handles[1], WM_MOUSEMOVE, None, mouse(140, 80));
                SendMessageW(handles[1], WM_LBUTTONUP, None, mouse(140, 80));
            }
            let picked = SESSION.with_borrow_mut(|session| session.as_mut().unwrap().result.take());
            let Some(Picked::Area(picture)) = picked else { panic!("{picked:?}") };
            assert_eq!((picture.width, picture.height, picture.at(0, 0)), (40, 30, Some(0x20_3264)));
            drop(windows);
            assert!(handles.iter().all(|window| unsafe { !IsWindow(Some(*window)).as_bool() }));
            assert!(SESSION.with_borrow(Option::is_none));

            let windows = open(session(Kind::Color)).unwrap();
            unsafe {
                SendMessageW(windows.0[0], WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0.into())), None);
                let mut message = MSG::default();
                assert_eq!(GetMessageW(&mut message, None, 0, 0).0, 0, "Esc ends it");
            }
        });
    }
}

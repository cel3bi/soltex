//! The app window. It exists only while it is open: closing it frees the graphics card and most of the memory, and the
//! services go on in the background.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use eframe::egui_wgpu;
use egui::{ViewportBuilder, ViewportCommand, vec2};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED, LoadImageW, SW_HIDE, SW_SHOWMAXIMIZED, SendMessageW,
    SetForegroundWindow, SetWindowPlacement, WINDOWPLACEMENT, WM_SETICON, WPF_RESTORETOMAXIMIZED,
};
use windows::core::{BOOL, PCWSTR};

use soltex_ui::{Look, Palette};

use crate::app::App;
use crate::hub::Event;
use crate::settings::{Destination, WINDOW, WindowPlace};
use crate::shell::Shell;
use crate::system;

/// Why the window closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Closed {
    #[default]
    ByPerson,
    ToQuit,
}

struct Window {
    app: Arc<App>,
    shell: Shell,
    look: Look,
    handle: isize,
    frames: u8,
    cloaked: bool,
    closed: Rc<RefCell<Closed>>,
}

/// Opens the window and returns once it has closed.
pub fn run(app: &Arc<App>, page: Option<(Destination, Option<String>)>) -> Result<Closed, String> {
    let closed = Rc::new(RefCell::new(Closed::ByPerson));
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Soltex")
            .with_inner_size(vec2(1120.0, 780.0))
            .with_min_inner_size(vec2(460.0, 420.0))
            .with_icon(Arc::new(egui::IconData::default())),
        renderer: eframe::Renderer::Wgpu,
        centered: true,
        run_and_return: true,
        wgpu_options: graphics(),
        ..Default::default()
    };
    let (owner, result) = (Arc::clone(app), Rc::clone(&closed));
    let ran = eframe::run_native("Soltex", options, Box::new(move |cc| Ok(Box::new(Window::new(owner, cc, page, result)))));
    app.hub.attach(None);
    app.window.store(0, Ordering::Relaxed);
    // Give back what only the window needed.
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
    ran.map_err(|error| error.to_string())?;
    let why = *closed.borrow();
    Ok(why)
}

fn graphics() -> egui_wgpu::WgpuConfiguration {
    use egui_wgpu::wgpu;
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = wgpu::Backends::DX12;
    // Settings pages don't need the fast graphics card.
    setup.power_preference = wgpu::PowerPreference::LowPower;
    // Nor the hundreds of megabytes a game would have set aside.
    let usual = Arc::clone(&setup.device_descriptor);
    setup.device_descriptor =
        Arc::new(move |adapter| wgpu::DeviceDescriptor { memory_hints: wgpu::MemoryHints::MemoryUsage, ..usual(adapter) });
    egui_wgpu::WgpuConfiguration { wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup), ..Default::default() }
}

fn handle_of(window: &impl raw_window_handle::HasWindowHandle) -> isize {
    match window.window_handle().map(|handle| handle.as_raw()) {
        Ok(raw_window_handle::RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

impl Window {
    fn new(
        app: Arc<App>,
        cc: &eframe::CreationContext<'_>,
        page: Option<(Destination, Option<String>)>,
        closed: Rc<RefCell<Closed>>,
    ) -> Self {
        let look = system::look(&app.settings);
        soltex_ui::fonts::install(&cc.egui_ctx);
        soltex_ui::apply(&cc.egui_ctx, look);
        let handle = handle_of(cc);
        system::paint_title_bar(handle, &Palette::from_ctx(&cc.egui_ctx));
        set_icon(handle);
        let cloaked = app.settings.get(&WINDOW).is_some_and(|place| restore(handle, place));
        app.hub.attach(Some(cc.egui_ctx.clone()));
        app.window.store(handle, Ordering::Relaxed);
        let mut shell = Shell::new(Arc::clone(&app), page.as_ref().map(|(page, _)| *page));
        if let Some((page, Some(anchor))) = &page {
            shell.go(&cc.egui_ctx, *page, Some(anchor));
        }
        Self { app, shell, look, handle, frames: 0, cloaked, closed }
    }

    fn quit(&self, ctx: &egui::Context) {
        *self.closed.borrow_mut() = Closed::ToQuit;
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

impl eframe::App for Window {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Some(event) = self.app.hub.take() {
            match event {
                Event::Show => front(ctx, self.handle),
                Event::Go(page, anchor) => {
                    front(ctx, self.handle);
                    self.shell.go(ctx, page, anchor.as_deref());
                }
                Event::Quit(answer) => {
                    let goes = self.app.may_quit(answer.is_some());
                    if let Some(answer) = answer {
                        let _ = answer.send(goes);
                    }
                    if goes {
                        self.quit(ctx);
                    }
                }
                Event::SystemLook | Event::Refresh => {}
            }
        }
        // Settings and Windows can both change the look; comparing is cheaper than following every path.
        let look = system::look(&self.app.settings);
        if look != self.look {
            self.look = look;
            self.app.follow_look();
            soltex_ui::apply(ctx, look);
            system::paint_title_bar(self.handle, &Palette::from_ctx(ctx));
        }
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Q)) {
            self.app.hub.send(Event::Quit(None));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if ui.input(|input| input.viewport().minimized == Some(true)) {
            self.shell.leave();
            return;
        }
        self.shell.ui(ui);
        if self.cloaked {
            // A maximized window stays unseen until it has drawn itself once.
            self.frames += 1;
            if self.frames > 2 {
                self.cloaked = false;
                cloak(self.handle, false);
            }
            ui.ctx().request_repaint();
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        Palette::new(self.look.mode, self.look.accent).canvas.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self) {
        if let Some(place) = place(self.handle) {
            self.app.settings.set_quietly(&WINDOW, Some(place));
        }
    }
}

/// The app's own icon at the sizes Windows draws it, from the program file.
fn set_icon(handle: isize) {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(HWND(handle as *mut _)).max(96) as i32;
        for (kind, points) in [(ICON_SMALL, 16), (ICON_BIG, 32)] {
            let size = points * dpi / 96;
            #[allow(clippy::manual_dangling_ptr)]
            let Ok(icon) = LoadImageW(Some(HINSTANCE(module.0)), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_SHARED) else {
                continue;
            };
            SendMessageW(HWND(handle as *mut _), WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
        }
    }
}

fn front(ctx: &egui::Context, handle: isize) {
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
    unsafe {
        let _ = SetForegroundWindow(HWND(handle as *mut _));
    }
}

fn cloak(handle: isize, on: bool) {
    let on = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(handle as *mut _), DWMWA_CLOAK, (&raw const on).cast(), size_of::<BOOL>() as u32);
    }
}

/// Puts the window where it was. Windows moves it if that place is no longer on a screen. Returns true when the window
/// is cloaked until it has drawn.
fn restore(handle: isize, place: WindowPlace) -> bool {
    if place.right - place.left < 300 || place.bottom - place.top < 200 {
        return false;
    }
    if place.maximized {
        cloak(handle, true);
    }
    let placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: if place.maximized { SW_SHOWMAXIMIZED.0 as u32 } else { SW_HIDE.0 as u32 },
        rcNormalPosition: RECT { left: place.left, top: place.top, right: place.right, bottom: place.bottom },
        ..Default::default()
    };
    unsafe {
        let _ = SetWindowPlacement(HWND(handle as *mut _), &placement);
    }
    place.maximized
}

fn place(handle: isize) -> Option<WindowPlace> {
    let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(HWND(handle as *mut _), &mut placement) }.ok()?;
    let RECT { left, top, right, bottom } = placement.rcNormalPosition;
    let maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32 || placement.flags.contains(WPF_RESTORETOMAXIMIZED);
    Some(WindowPlace { left, top, right, bottom, maximized })
}

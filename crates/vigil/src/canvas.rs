//! What the lock's windows are drawn with. The graphics card if it works, Windows' own software version of it if it doesn't, plain
//! drawing without either, and a few plain words if nothing else is left: whoever comes back always has something to type at.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1CreateDevice, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1DeviceContext, ID2D1Factory,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DEFAULT_GUI_FONT, DT_CENTER, DT_NOPREFIX, DeleteObject, DrawTextW, FillRect, GetDC, GetStockObject, HDC, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::{Interface, Result};

use crate::home::Home;
use crate::paint::{BGRX, Fonts, Paint};
use crate::theme::Rgb;

/// A window's own part of it.
#[derive(Default)]
pub(crate) struct Surface {
    chain: Option<Chain>,
}

struct Chain {
    device: u64,
    size: (u32, u32),
    swap: IDXGISwapChain1,
}

impl Surface {
    /// Gives back the memory. What was last drawn stays on the window.
    pub(crate) fn let_go(&mut self) {
        self.chain = None;
    }

    pub(crate) fn is_held(&self) -> bool {
        self.chain.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Way {
    Card,
    Software,
    Plain,
    Words,
}

impl Way {
    fn name(self) -> &'static str {
        match self {
            Self::Card => "the graphics card",
            Self::Software => "software",
            Self::Plain => "plain drawing",
            Self::Words => "words only",
        }
    }
}

struct Gpu {
    device: IDXGIDevice3,
    factory: IDXGIFactory2,
    context: ID2D1DeviceContext,
    /// Slow, so only when asked: keep what each drawing comes out as.
    #[cfg(test)]
    looks: std::cell::Cell<bool>,
    #[cfg(test)]
    seen: std::cell::RefCell<Vec<u8>>,
}

// Made on one thread and handed to another, which is the only one to use it from then on.
unsafe impl Send for Gpu {}

enum Tools {
    Gpu(Gpu),
    Plain(ID2D1DCRenderTarget),
    Words,
}

/// If there's nothing better to draw with: a color, and what to say.
pub(crate) struct Plainly {
    pub(crate) board: Rgb,
    pub(crate) text: String,
}

pub(crate) struct Canvas {
    home: Home,
    fonts: Option<Fonts>,
    way: Way,
    tools: Option<Tools>,
    coming: Option<Receiver<Result<Gpu>>>,
    since: Instant,
    /// Changes with every new device, so nothing made for an old one is used with it.
    device: u64,
}

/// A driver that takes longer than this to answer is one to do without.
const PATIENCE: Duration = Duration::from_secs(3);
/// Something that breaks sooner than this after it was made doesn't get another try.
const LASTING: Duration = Duration::from_secs(30);

impl Canvas {
    /// Starts getting things ready, which can take a while.
    pub(crate) fn new(home: &Home, way: Way) -> Self {
        let mut canvas = Self { home: home.clone(), fonts: None, way, tools: None, coming: None, since: Instant::now(), device: 0 };
        if way == Way::Card {
            let (send, coming) = channel();
            let started = std::thread::Builder::new().name("Vigil graphics".into()).spawn(move || {
                let _ = send.send(Gpu::new(Way::Card));
            });
            canvas.coming = started.is_ok().then_some(coming);
        }
        canvas
    }

    /// Draws on the window, unless it's `going`. Slow: the first time it waits for the graphics card, and then for whatever the driver feels like.
    pub(crate) fn draw(
        &mut self,
        window: HWND,
        (width, height): (i32, i32),
        surface: &mut Surface,
        scene: &dyn Fn(&Paint<'_>) -> Result<()>,
        plainly: &dyn Fn() -> Plainly,
        going: &dyn Fn() -> bool,
    ) {
        let size = (width.max(1) as u32, height.max(1) as u32);
        loop {
            if self.tools.is_none() {
                self.get_ready();
            }
            if self.fonts.is_none() && !matches!(self.tools, Some(Tools::Words)) {
                match Fonts::new() {
                    Ok(fonts) => self.fonts = Some(fonts),
                    Err(error) => {
                        self.give_up(Way::Words, &error);
                        continue;
                    }
                }
            }
            let drawn = match (&self.tools, &self.fonts) {
                (Some(Tools::Gpu(gpu)), Some(fonts)) => gpu.draw(window, size, surface, self.device, fonts, scene),
                (Some(Tools::Plain(target)), Some(fonts)) => {
                    let dc = Dc::of(window);
                    draw_plain(target, dc.1, size, self.device, fonts, scene)
                }
                _ => {
                    say(&Dc::of(window), size, &plainly());
                    Ok(())
                }
            };
            match drawn {
                Ok(()) => return,
                Err(_) if going() => return, // of course it failed
                Err(error) => {
                    surface.let_go();
                    // One that has worked for a while gets a second chance: a driver update takes the device away, for one.
                    let next = match self.way {
                        way if self.since.elapsed() > LASTING => way,
                        Way::Card => Way::Software,
                        Way::Software => Way::Plain,
                        Way::Plain | Way::Words => Way::Words,
                    };
                    self.give_up(next, &error);
                }
            }
        }
    }

    /// Nothing will be drawn for a while: gives back what's only kept to draw faster.
    pub(crate) fn rest(&self) {
        if let Some(fonts) = &self.fonts {
            fonts.pictures.borrow_mut().clear();
        }
        if let Some(Tools::Gpu(gpu)) = &self.tools {
            unsafe { gpu.device.Trim() };
        }
    }

    fn give_up(&mut self, next: Way, error: &windows::core::Error) {
        self.home.log(format!("Drawing with {} failed ({:08X}); now with {}.", self.way.name(), error.code().0, next.name()));
        (self.tools, self.coming, self.way) = (None, None, next);
    }

    fn get_ready(&mut self) {
        let left = PATIENCE.saturating_sub(self.since.elapsed());
        let made = match self.coming.as_ref().map(|coming| coming.recv_timeout(left)) {
            Some(Err(_)) => {
                self.way = Way::Plain; // it may still have hold of the driver
                None
            }
            Some(Ok(made)) => Some(made),
            None => None,
        };
        self.coming = None;
        let made = made.or_else(|| (self.way <= Way::Software).then(|| Gpu::new(self.way)));
        let tools = match made {
            Some(Ok(gpu)) => Tools::Gpu(gpu),
            Some(Err(error)) => {
                let next = if self.way == Way::Card { Way::Software } else { Way::Plain };
                self.give_up(next, &error);
                return self.get_ready();
            }
            None if self.way == Way::Words => Tools::Words,
            None => match plain() {
                Ok(target) => Tools::Plain(target),
                Err(error) => {
                    self.give_up(Way::Words, &error);
                    Tools::Words
                }
            },
        };
        self.tools = Some(tools);
        self.device += 1;
        self.since = Instant::now();
    }
}

impl Gpu {
    fn new(way: Way) -> Result<Self> {
        let kind = if way == Way::Card { D3D_DRIVER_TYPE_HARDWARE } else { D3D_DRIVER_TYPE_WARP };
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device: IDXGIDevice3 = device.ok_or_else(windows::core::Error::empty)?.cast()?;
            let factory = device.GetAdapter()?.GetParent()?;
            let context = D2D1CreateDevice(&device, None)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            Ok(Self {
                device,
                factory,
                context,
                #[cfg(test)]
                looks: Default::default(),
                #[cfg(test)]
                seen: Default::default(),
            })
        }
    }

    /// It's copied to the window rather than swapped with it: that also works on one that lets clicks through, and leaves the window
    /// to plain drawing if this ever has to be given up.
    fn chain(&self, window: HWND, (width, height): (u32, u32)) -> Result<IDXGISwapChain1> {
        let about = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        unsafe {
            let swap = self.factory.CreateSwapChainForHwnd(&self.device, window, &about, None, None)?;
            self.factory.MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES)?;
            Ok(swap)
        }
    }

    fn draw(
        &self,
        window: HWND,
        size: (u32, u32),
        surface: &mut Surface,
        device: u64,
        fonts: &Fonts,
        scene: &dyn Fn(&Paint<'_>) -> Result<()>,
    ) -> Result<()> {
        if !surface.chain.as_ref().is_some_and(|chain| chain.device == device && chain.size == size) {
            surface.let_go();
            surface.chain = Some(Chain { device, size, swap: self.chain(window, size)? });
        }
        let Some(Chain { swap, .. }) = &surface.chain else { return Ok(()) };
        unsafe {
            let back: IDXGISurface = swap.GetBuffer(0)?;
            let about = bitmap(D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
            let target = self.context.CreateBitmapFromDxgiSurface(&back, Some(&about))?;
            self.context.SetTarget(&target);
            self.context.BeginDraw();
            let drawn = Paint::new(&self.context, fonts, device, size).and_then(|paint| scene(&paint));
            let ended = self.context.EndDraw(None, None);
            self.context.SetTarget(None);
            ended.and(drawn)?;
            #[cfg(test)]
            if self.looks.get() {
                self.look(&target, size)?;
            }
            swap.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
}

fn bitmap(options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 { pixelFormat: BGRX, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() }
}

fn plain() -> Result<ID2D1DCRenderTarget> {
    let about = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: BGRX,
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?.CreateDCRenderTarget(&about) }
}

fn draw_plain(
    target: &ID2D1DCRenderTarget,
    dc: HDC,
    size: (u32, u32),
    device: u64,
    fonts: &Fonts,
    scene: &dyn Fn(&Paint<'_>) -> Result<()>,
) -> Result<()> {
    unsafe {
        target.BindDC(dc, &whole(size))?;
        target.BeginDraw();
        let drawn = Paint::new(target, fonts, device, size).and_then(|paint| scene(&paint));
        target.EndDraw(None, None).and(drawn)
    }
}

fn whole((width, height): (u32, u32)) -> RECT {
    RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }
}

/// A window's, for as long as this lives.
struct Dc(HWND, HDC);

impl Dc {
    fn of(window: HWND) -> Self {
        Self(window, unsafe { GetDC(Some(window)) })
    }
}

impl Drop for Dc {
    fn drop(&mut self) {
        unsafe { ReleaseDC(Some(self.0), self.1) };
    }
}

/// The color all over, and the words in the middle.
fn say(dc: &Dc, size: (u32, u32), what: &Plainly) {
    let Rgb(red, green, blue) = what.board;
    let color = COLORREF(u32::from(red) | u32::from(green) << 8 | u32::from(blue) << 16);
    let mut area = whole(size);
    let mut text: Vec<u16> = what.text.encode_utf16().collect();
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc.1, &area, brush);
        let _ = DeleteObject(brush.into());
        SetBkMode(dc.1, TRANSPARENT);
        SetTextColor(dc.1, COLORREF(0xFF_FFFF));
        SelectObject(dc.1, GetStockObject(DEFAULT_GUI_FONT));
        area.top = area.bottom / 2 - 20;
        DrawTextW(dc.1, &mut text, &mut area, DT_CENTER | DT_NOPREFIX);
    }
}

#[cfg(test)]
impl Gpu {
    /// Keeps what was drawn, as RGB.
    fn look(&self, target: &windows::Win32::Graphics::Direct2D::ID2D1Bitmap1, (width, height): (u32, u32)) -> Result<()> {
        use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
        use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_MAP_OPTIONS_READ};
        unsafe {
            let about = bitmap(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
            let copy = self.context.CreateBitmap(D2D_SIZE_U { width, height }, None, 0, &about)?;
            copy.CopyFromBitmap(None, target, None)?;
            let there = copy.Map(D2D1_MAP_OPTIONS_READ)?;
            let row = |y: u32| std::slice::from_raw_parts(there.bits.add((y * there.pitch) as usize), width as usize * 4);
            let seen = (0..height).flat_map(|y| row(y).as_chunks::<4>().0.iter().flat_map(|bgr| [bgr[2], bgr[1], bgr[0]])).collect();
            self.seen.replace(seen);
            copy.Unmap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VigilConfig;
    use crate::film::Picture;
    use crate::home::scratch::Scratch;
    use crate::preview::on_bitmap;
    use crate::scene::Stage;
    use crate::testing::desktop::Hidden;
    use crate::window::Window;

    const SIZE: (i32, i32) = (1280, 720);

    /// The prompt, on a window, drawn this way. What came out of it, if it can be read back.
    fn drawn(way: Way, home: &Home) -> (Way, Option<Vec<u8>>) {
        let _desktop = Hidden::for_this_thread();
        let window = Window::new(crate::displays::Area { x: 0, y: 0, width: SIZE.0, height: SIZE.1 }, false).unwrap();
        let mut surface = Surface::default();
        let mut canvas = Canvas::new(home, way);
        let stage = stage(home);
        let plainly = || Plainly { board: Rgb::BLACK, text: "Enter PIN".into() };
        canvas.draw(window.handle(), SIZE, &mut surface, &|paint| stage.draw(paint, 1e6, None), &plainly, &|| false);
        canvas.rest();
        if let Some(Tools::Gpu(gpu)) = &canvas.tools {
            gpu.looks.set(true);
        }
        canvas.draw(window.handle(), SIZE, &mut surface, &|paint| stage.draw(paint, 1e6, None), &plainly, &|| false); // and again
        let seen = if let Some(Tools::Gpu(gpu)) = &canvas.tools { Some(gpu.seen.take()) } else { None };
        (canvas.way, seen)
    }

    fn stage(home: &Home) -> Stage {
        let mut stage = Stage::new(home, &VigilConfig::default(), &|file, _| Picture::still(&file));
        stage.reveal(0.0);
        stage.set_entered(4);
        stage.fit(SIZE.0, SIZE.1);
        // It shows the time, and the next minute can begin in between.
        stage.clock(crate::clock::Stamp { year: 2026, month: 12, day: 9, hour: 14, minute: 46, second: 0, ms: 0, offset: 0 });
        stage
    }

    #[test]
    fn the_same_picture_whatever_draws_it() {
        let home = Scratch::new();
        let _com = crate::mf::Com::start();
        // Words are drawn a little differently by each, so only how much is different counts.
        let expected = on_bitmap((SIZE.0 as u32, SIZE.1 as u32), |paint| stage(&home).draw(paint, 1e6, None)).unwrap();
        let expected: Vec<u8> = expected.rgba.as_chunks::<4>().0.iter().flat_map(|rgba| [rgba[0], rgba[1], rgba[2]]).collect();
        for way in [Way::Card, Way::Software] {
            // Without a graphics card, the first is the second.
            let (_, seen) = std::thread::scope(|scope| scope.spawn(|| drawn(way, &home)).join()).unwrap();
            let seen = seen.expect("drawn by Direct3D");
            assert_eq!(seen.len(), expected.len());
            let far = seen.iter().zip(&expected).filter(|(a, b)| a.abs_diff(**b) > 48).count();
            assert!(far < seen.len() / 1000, "{way:?}: {far} of {} are different", seen.len());
        }
    }

    #[test]
    fn there_is_always_something_to_draw_with() {
        let home = Scratch::new();
        for way in [Way::Plain, Way::Words] {
            let (used, _) = std::thread::scope(|scope| scope.spawn(|| drawn(way, &home)).join()).unwrap();
            assert_eq!(used, way);
        }
        // Each one that breaks is followed by the next.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _desktop = Hidden::for_this_thread();
                let window = Window::new(crate::displays::Area { x: 0, y: 0, width: 200, height: 100 }, false).unwrap();
                let mut canvas = Canvas::new(&home, Way::Software);
                let broken = |_: &Paint<'_>| Err(windows::Win32::Foundation::E_FAIL.into());
                let plainly = || Plainly { board: Rgb::BLACK, text: "Enter PIN".into() };
                canvas.draw(window.handle(), (200, 100), &mut Surface::default(), &broken, &plainly, &|| false);
                assert_eq!(canvas.way, Way::Words);
            });
        });
        let log = home.log_text();
        assert!(log.contains("Drawing with software failed (80004005); now with plain drawing."), "{log}");
        assert!(log.contains("now with words only."), "{log}");
    }
}

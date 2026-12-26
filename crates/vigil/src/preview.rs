//! Pictures of what the lock shows, for the settings. Drawn by the same code as the lock itself.

use std::path::PathBuf;

use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1CreateFactory, ID2D1Factory,
};
use windows::Win32::Graphics::Imaging::{GUID_WICPixelFormat32bppBGR, WICBitmapCacheOnLoad};
use windows::core::Result;

use crate::backdrop::{Backdrop, Idle, SHADE, headline};
use crate::clock::{Stamp, date_text, time_text};
use crate::config::{ClockPlace, Credential, MonitorMode, VigilConfig};
use crate::film::Picture;
use crate::home::Home;
use crate::mf::Com;
use crate::paint::{BGRX, Font, Fonts, Frame, Paint, Rect};
use crate::picture::imaging;
use crate::scene::{Alarm, Stage, at_zero, tells};
use crate::theme::{Palette, Rgb};

/// Something the lock can look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewState {
    /// Just locked.
    LockedIn,
    /// The prompt, with nothing typed yet.
    Prompt,
    /// With this many characters typed.
    Typing(usize),
    /// After a wrong try, with this many left.
    WrongTry(i32),
    CapsLock,
    /// The alarm, with this many seconds left.
    Alarm(i32),
    /// The alarm goes on after zero.
    Expired,
    /// The last thing it shows.
    Final,
    /// The alarm on the monitors without the prompt, with this many seconds left.
    AlarmElsewhere(i32),
    /// What a monitor shows while nobody's there.
    Idle(MonitorMode),
    /// The lock screen in little, with the words bigger than life so that they can be read. Made for 480 by 270.
    LockThumbnail,
    /// Too small for words: only the clock and the box. Tells themes apart.
    TinyThumbnail,
    /// The alarm in little, this many milliseconds after the screens lit up. `None`: between two times.
    AlarmThumbnail(Option<u32>),
}

/// Red, green, blue and alpha, from the top left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Draws it at this size, in pixels. Slow, a few to a few hundred milliseconds with one of the owner's pictures: call it from a
/// worker thread.
pub fn render_preview(home: &Home, config: &VigilConfig, state: PreviewState, size: (u32, u32)) -> std::result::Result<Image, String> {
    render(home, config, state, size, Stamp::now())
        .map_err(|error| format!("The preview couldn't be drawn. {}", error.message().trim()).trim_end().to_owned())
}

/// Long after anything has stopped moving.
const LATER: f64 = 1e6;

pub(crate) fn render(home: &Home, config: &VigilConfig, state: PreviewState, size: (u32, u32), when: Stamp) -> Result<Image> {
    let _com = Com::start();
    let still = |file: PathBuf, _: &'static str| Picture::still(&file);
    on_bitmap(size, |paint| {
        let stage = || {
            let mut stage = Stage::new(home, config, &still);
            stage.fit(size.0 as i32, size.1 as i32);
            stage.reveal(0.0);
            stage.clock(when);
            stage
        };
        let alarm = |stage: &mut Stage, seconds| {
            stage.alarm(
                home,
                Alarm { seconds, alerted: config.alert_sealed.is_some(), recording: config.camera_on, trying: false },
                &still,
                0.0,
            );
        };
        match state {
            PreviewState::LockedIn => {
                let mut stage = stage();
                stage.lock_in(LATER);
                stage.draw(paint, LATER + 1000.0, None)
            }
            PreviewState::Prompt => stage().draw(paint, LATER, None),
            PreviewState::Typing(count) => {
                let mut stage = stage();
                stage.set_entered(count);
                stage.draw(paint, LATER, None)
            }
            PreviewState::WrongTry(left) => {
                let mut stage = stage();
                stage.wrong(left);
                stage.draw(paint, LATER, None)
            }
            PreviewState::CapsLock => {
                let mut stage = stage();
                stage.set_caps(true);
                stage.draw(paint, LATER, None)
            }
            PreviewState::Alarm(left) => {
                let mut stage = stage();
                alarm(&mut stage, left);
                stage.draw(paint, LATER, None)
            }
            PreviewState::Expired => {
                let mut stage = stage();
                alarm(&mut stage, 0);
                stage.expired();
                stage.draw(paint, LATER, None)
            }
            PreviewState::Final => {
                let mut stage = stage();
                alarm(&mut stage, 0);
                stage.finish();
                stage.draw(paint, LATER + 1680.0, None)
            }
            PreviewState::AlarmElsewhere(left) => {
                let mut backdrop = Backdrop::new(home, config, config.alarm_words_everywhere, &still, 0.0);
                backdrop.second(left, 0.0);
                backdrop.draw(paint, LATER, Rgb::BLACK)
            }
            PreviewState::Idle(mode) => match Idle::new(home, config, mode, &still) {
                Some(mut idle) => {
                    idle.clock(when);
                    idle.hold_still();
                    idle.draw(paint)
                }
                None => {
                    paint.clear(Rgb::BLACK);
                    Ok(())
                }
            },
            PreviewState::LockThumbnail => lock_thumbnail(home, config, paint, when),
            PreviewState::TinyThumbnail => tiny_thumbnail(config, paint, when),
            PreviewState::AlarmThumbnail(lit) => {
                paint.soft();
                let mut backdrop = Backdrop::new(home, config, false, &still, 0.0);
                if lit.is_some() {
                    backdrop.second(0, LATER);
                }
                backdrop.draw(paint, LATER + f64::from(lit.unwrap_or(0)), Rgb::BLACK)?;
                alarm_thumbnail(config, paint, backdrop.needs_panel())
            }
        }
    })
}

/// Draws without a window, a graphics card or a screen.
pub(crate) fn on_bitmap((width, height): (u32, u32), draw: impl FnOnce(&Paint<'_>) -> Result<()>) -> Result<Image> {
    let (width, height) = (width.clamp(1, 8192), height.clamp(1, 8192));
    unsafe {
        let bitmap = imaging()?.CreateBitmap(width, height, &GUID_WICPixelFormat32bppBGR, WICBitmapCacheOnLoad)?;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let about = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: BGRX,
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = factory.CreateWicBitmapRenderTarget(&bitmap, &about)?;
        let fonts = Fonts::new()?;
        target.BeginDraw();
        let drawn = Paint::new(&target, &fonts, 0, (width, height)).and_then(|paint| draw(&paint));
        target.EndDraw(None, None).and(drawn)?;
        let mut rgba = vec![0; width as usize * height as usize * 4];
        bitmap.CopyPixels(std::ptr::null(), width * 4, &mut rgba)?;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        Ok(Image { width, height, rgba })
    }
}

fn secret_word(config: &VigilConfig) -> &'static str {
    if config.credential == Credential::Password { "Enter password" } else { "Enter PIN" }
}

fn lock_thumbnail(home: &Home, config: &VigilConfig, paint: &Paint<'_>, when: Stamp) -> Result<()> {
    let palette = Palette::of(config);
    let frame = Frame::fit(paint, 480.0, 270.0);
    paint.soft();
    paint.clear(palette.board);
    let behind = home.picture(config.backdrop.as_deref()).map(|file| Picture::still(&file)).filter(|picture| !picture.failed());
    if let Some(behind) = &behind {
        behind.draw(paint, paint.all());
        paint.fill(paint.all(), Rgb::BLACK, config.backdrop_dim as f32 / 100.0);
    }
    // Enlarged half as much as on the screen: what's here is already drawn bigger than life.
    let size = 1.0 + (config.text_size - 100) as f32 / 200.0;
    let center = config.clock_place == ClockPlace::Center;

    let mut lines = Vec::new();
    if config.show_clock {
        lines.push((paint.fonts.line(&time_text(config, when), Font::Display, 38.0)?, palette.ink, 0.0, 0.0));
    }
    if config.show_date {
        let color = if behind.is_some() { palette.ink_bright } else { palette.ink_muted };
        lines.push((paint.fonts.line(&date_text(when), Font::Ui, 9.0)?, color, 0.0, 2.0));
    }
    if config.keep_awake && !center {
        lines.push((paint.fonts.line("awake", Font::Code, 7.5)?, palette.accent, 5.0, 2.0));
    }
    let height: f32 = lines.iter().map(|(words, _, over, _)| words.height + over).sum();
    paint.frame(if center { frame.at(240.0, 34.0 - (size - 1.0) * 80.0, size) } else { frame.at(29.0, 246.0 - height * size, size) });
    let mut y = 0.0;
    for (words, color, over, left) in lines {
        y += over;
        paint.words(&words, if center { (left - words.width) / 2.0 } else { left }, y, color, 1.0);
        y += words.height;
    }

    if let Some(note) = &config.note {
        let words = paint.fonts.cut(note, Font::Display, 11.0, 300.0)?;
        paint.frame(frame.at((480.0 - words.width * size) / 2.0, 117.0 - words.height * size, size));
        paint.words(&words, 0.0, 0.0, palette.ink, 1.0);
    }

    paint.frame(frame.at((480.0 - 132.0 * size) / 2.0, 128.0, size));
    let slot = Rect::new(0.0, 0.0, 132.0, 16.0);
    paint.fill_rounded(slot, 1.0, palette.input, 1.0);
    paint.outline(slot, 1.0, 0.8, palette.accent);
    let words = paint.fonts.line(secret_word(config), Font::Ui, 7.5)?;
    paint.words(&words, 6.8, (16.0 - words.height) / 2.0, palette.ink_muted, 1.0);
    Ok(())
}

/// Bigger than life, or the one thing that tells the themes apart wouldn't show.
fn tiny_thumbnail(config: &VigilConfig, paint: &Paint<'_>, when: Stamp) -> Result<()> {
    let palette = Palette::of(config);
    let frame = Frame::fit(paint, 480.0, 270.0);
    paint.soft();
    paint.clear(palette.board);
    paint.frame(frame);
    if config.show_clock {
        let brief = VigilConfig { clock_hours: config.clock_hours, ..Default::default() };
        let words = paint.fonts.line(&time_text(&brief, when), Font::Display, 64.0)?;
        paint.words(&words, 29.0, 246.0 - words.height, palette.ink, 1.0);
    }
    let slot = Rect::new(130.0, 64.0, 220.0, 44.0);
    paint.fill_rounded(slot, 1.0, palette.input, 1.0);
    paint.outline(slot, 1.0, 5.0, palette.accent);
    Ok(())
}

/// Laid out as the lock lays it out, and the words a good deal bigger than life.
fn alarm_thumbnail(config: &VigilConfig, paint: &Paint<'_>, needs_panel: bool) -> Result<()> {
    const WIDE: f32 = 264.0;
    let (number, big, white) = (config.alarm_number, config.alarm_big_headline, Rgb::WHITE);
    let top = match (big, number) {
        (true, true) => 24.0,
        (true, false) => 52.0,
        (false, true) => 32.0,
        (false, false) => 112.0,
    };
    let frame = Frame::fit(paint, 480.0, 270.0);
    let title = paint.fonts.line(headline(config), Font::Display, 36.0)?;
    let tells = tells(config, config.alert_sealed.is_some(), config.camera_on);
    let message = config.alarm_message.clone().unwrap_or_else(|| at_zero(config));
    let mut lines = Vec::new();
    let mut below = 26.0;
    for (text, size, over) in [(if big { "" } else { headline(config) }, 15.5, 8.0), (tells, 13.0, 5.0), (message.as_str(), 13.0, 3.0)] {
        if !text.is_empty() {
            let words = paint.fonts.lines(text, Font::Code, size, WIDE, false)?;
            let y = below + over;
            below = y + words.height;
            lines.push((words, y));
        }
    }
    let slot = if big && number { 130.0 } else { 112.0 };
    paint.frame(frame);
    if needs_panel {
        let over = f32::max(0.0, top - 10.0);
        let width = WIDE.max(if big { title.width.min(400.0) } else { 0.0 }) + 36.0;
        paint.fill_rounded(Rect::new((480.0 - width) / 2.0, over, width, slot + below + 12.0 - over), 2.0, Rgb::BLACK, SHADE);
    }
    if number {
        let words = paint.fonts.line(&config.countdown_seconds.to_string(), Font::Display, if big { 44.0 } else { 56.0 })?;
        paint.words(&words, (480.0 - words.width) / 2.0, if big { 68.0 } else { 32.0 }, white, 1.0);
    }
    if big {
        let smaller = (400.0 / title.width).min(1.0);
        paint.frame(frame.at((480.0 - title.width * smaller) / 2.0, top, smaller));
        paint.words(&title, 0.0, 0.0, white, 1.0);
    }
    paint.frame(frame.at((480.0 - WIDE) / 2.0, slot, 1.0));
    let field = Rect::new(0.0, 0.0, WIDE, 26.0);
    paint.fill_rounded(field, 1.0, Rgb::BLACK, 64.0 / 255.0);
    paint.outline(field, 1.0, 1.0, white);
    let words = paint.fonts.line(secret_word(config), Font::Ui, 12.5)?;
    paint.words(&words, 10.0, (26.0 - words.height) / 2.0, white, 0.8);
    for (words, y) in &lines {
        paint.words(words, 0.0, *y, white, 1.0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AlarmScreens, ExpiryAction};
    use crate::home::scratch::Scratch;

    const WHEN: Stamp = Stamp { year: 2026, month: 12, day: 9, hour: 14, minute: 46, second: 0, ms: 0, offset: 0 };

    fn at(image: &Image, x: u32, y: u32) -> Rgb {
        let from = ((y * image.width + x) * 4) as usize;
        Rgb(image.rgba[from], image.rgba[from + 1], image.rgba[from + 2])
    }

    /// Everything that isn't this color fits in here: left, top, right, bottom.
    fn drawn(image: &Image, on: Rgb) -> Option<(u32, u32, u32, u32)> {
        let mut found: Option<(u32, u32, u32, u32)> = None;
        for y in 0..image.height {
            for x in 0..image.width {
                if at(image, x, y) != on {
                    let (left, top, right, bottom) = found.unwrap_or((x, y, x, y));
                    found = Some((left.min(x), top.min(y), right.max(x), bottom.max(y)));
                }
            }
        }
        found
    }

    #[test]
    fn the_approved_look() {
        let home = Scratch::new();
        let config = VigilConfig::default();
        let draw = |state| render(&home, &config, state, (1600, 900), WHEN).unwrap();
        let board = Rgb(0x18, 0x18, 0x18);
        let prompt = draw(PreviewState::Prompt);
        assert_eq!((prompt.width, prompt.height, prompt.rgba.len()), (1600, 900, 1600 * 900 * 4));
        assert_eq!((at(&prompt, 0, 0), at(&prompt, 1599, 899)), (board, board));
        assert_eq!(at(&prompt, 900, 455), Rgb(0x31, 0x31, 0x31), "the box");
        assert_eq!(at(&prompt, 800, 436), board, "over it");
        // The clock is low on the left, and the box in the middle.
        let (left, _, _, bottom) = drawn(&prompt, board).unwrap();
        assert!((98..110).contains(&left) && (800..813).contains(&bottom), "{left} {bottom}");
        assert_ne!(draw(PreviewState::Typing(3)), prompt);
        assert_ne!(draw(PreviewState::WrongTry(2)), draw(PreviewState::WrongTry(1)));

        let alarm = draw(PreviewState::Alarm(57));
        assert_eq!((at(&alarm, 0, 0), at(&alarm, 1599, 899)), (Rgb(0xB4, 0x23, 0x18), Rgb(0xB4, 0x23, 0x18)));
        assert_eq!(draw(PreviewState::AlarmElsewhere(57)).rgba[..4], [0xB4, 0x23, 0x18, 255]);
        assert_eq!(drawn(&draw(PreviewState::Idle(MonitorMode::Black)), Rgb::BLACK), None);
        assert_eq!(drawn(&draw(PreviewState::Idle(MonitorMode::Picture)), Rgb::BLACK), None, "there's no picture");
        let (left, top, right, bottom) = drawn(&draw(PreviewState::Idle(MonitorMode::Clock)), Rgb::BLACK).unwrap();
        assert!((left + right).abs_diff(1600) < 12 && top > 300 && bottom < 600);
    }

    #[test]
    fn a_fading_prompt_over_an_idle_clock() {
        let home = Scratch::new();
        let config = VigilConfig::default();
        let open: crate::scene::OpenPicture<'_> = &|file, _| Picture::still(&file);
        let draw = |now: f64| {
            let _com = Com::start();
            on_bitmap((320, 180), |paint| {
                let mut stage = Stage::new(&home, &config, open);
                stage.reveal(0.0);
                stage.conceal(LATER);
                let mut idle = Idle::new(&home, &config, MonitorMode::Clock, open).unwrap();
                idle.hold_still();
                stage.draw(paint, now, Some(&idle))
            })
            .unwrap()
        };
        let (before, during, after) = (draw(LATER), draw(LATER + 100.0), draw(LATER + 700.0));
        assert_eq!((at(&before, 0, 0), at(&after, 0, 0)), (Rgb(0x18, 0x18, 0x18), Rgb::BLACK));
        assert!((1..0x18).contains(&at(&during, 0, 0).0), "in between");
        assert_ne!(drawn(&after, Rgb::BLACK), None, "the clock is still there");
    }

    #[test]
    fn words_never_run_into_each_other_on_any_monitor() {
        let home = Scratch::new();
        for size in [(1600, 900), (1280, 720), (1024, 768), (3840, 2160), (1080, 1920), (3440, 1440)] {
            for text_size in crate::config::TEXT_SIZES {
                let config = VigilConfig { text_size, black_background: true, show_clock: false, show_date: false, ..Default::default() };
                let config = VigilConfig { keep_awake: false, ..config };
                let image = render(&home, &config, PreviewState::WrongTry(2), size, WHEN).unwrap();
                let (left, top, right, bottom) = drawn(&image, Rgb::BLACK).unwrap();
                assert!((left + right).abs_diff(size.0) <= 2, "in the middle on {size:?} at {text_size}: {left} {right}");
                assert!(top > size.1 / 4 && bottom < size.1 * 3 / 4, "{size:?} {text_size}: {top} {bottom}");
            }
        }
    }

    /// Draws everything into the folder in VIGIL_SCREENS, to look at.
    #[test]
    #[ignore = "for looking at, not for checking"]
    fn pictures() {
        let folder = PathBuf::from(std::env::var_os("VIGIL_SCREENS").expect("VIGIL_SCREENS"));
        let home = Scratch::new();
        std::fs::create_dir_all(home.pictures()).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let _com = Com::start();
        let hills: Vec<u8> =
            (0..900u32).flat_map(|y| (0..1600u32).flat_map(move |x| [(y / 4) as u8, (x / 7) as u8, ((x + y) / 10) as u8, 255])).collect();
        crate::picture::save(&home.pictures().join("hills.png"), crate::picture::Kind::Png, 1600, 900, &hills).unwrap();
        let usual = VigilConfig { alert_sealed: Some("x".into()), camera_on: true, expiry: ExpiryAction::ShutDown, ..Default::default() };
        let own = VigilConfig {
            backdrop: Some("hills.png".into()),
            note: Some("Back at three. Please don't switch it off, it's still working on something.".into()),
            ..usual.clone()
        };
        let loud = VigilConfig {
            alarm_headline: Some("Get away from my computer".into()),
            alarm_message: Some("You're on camera, and I'm on my way back.".into()),
            alarm_big_headline: true,
            alarm_picture: Some("hills.png".into()),
            alarm_words_everywhere: true,
            alarm_screens: AlarmScreens::All,
            ..usual.clone()
        };
        let password = VigilConfig { credential: Credential::Password, ..usual.clone() };
        let large = VigilConfig { text_size: 175, theme: "ember".into(), clock_place: ClockPlace::Center, ..own.clone() };
        use PreviewState::*;
        for (name, config, state, size) in [
            ("1-lock-in", &usual, LockedIn, (1600, 900)),
            ("2-prompt", &usual, Prompt, (1600, 900)),
            ("3-typing", &usual, Typing(4), (1600, 900)),
            ("3-wrong", &usual, WrongTry(2), (1600, 900)),
            ("3-caps", &password, CapsLock, (1600, 900)),
            ("4-countdown", &usual, Alarm(57), (1600, 900)),
            ("4-expired", &usual, Expired, (1600, 900)),
            ("5-final", &usual, Final, (1600, 900)),
            ("6-other-monitor", &usual, AlarmElsewhere(57), (1600, 900)),
            ("7-last-ten", &usual, Alarm(7), (1600, 900)),
            ("8-idle-clock", &own, Idle(MonitorMode::Clock), (1600, 900)),
            ("9-own-prompt", &own, Prompt, (1600, 900)),
            (
                "9-own-large-long",
                &VigilConfig { note: Some("Back in an hour or so. ".repeat(5).trim().into()), ..large.clone() },
                Prompt,
                (1280, 720),
            ),
            ("9-own-large", &large, Prompt, (1600, 900)),
            ("9-own-large-small-monitor", &large, WrongTry(1), (1280, 720)),
            ("9-own-alarm", &loud, Alarm(57), (1600, 900)),
            ("9-own-alarm-elsewhere", &loud, AlarmElsewhere(57), (1600, 900)),
            ("9-own-final", &loud, Final, (1600, 900)),
            ("thumb-lock", &usual, LockThumbnail, (960, 540)),
            ("thumb-lock-own", &own, LockThumbnail, (960, 540)),
            ("thumb-tiny", &usual, TinyThumbnail, (240, 135)),
            ("thumb-alarm", &usual, AlarmThumbnail(None), (960, 540)),
            ("thumb-alarm-own", &loud, AlarmThumbnail(Some(100)), (960, 540)),
        ] {
            let mut image = render(&home, config, state, size, WHEN).unwrap();
            image.rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
            let file = folder.join(format!("{name}.png"));
            crate::picture::save(&file, crate::picture::Kind::Png, image.width, image.height, &image.rgba).unwrap();
        }
    }
}

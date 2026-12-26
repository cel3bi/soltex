//! What fills whole monitors: the alarm, and on idle ones a dim clock or the owner's picture. Times as in `scene`.

use std::cell::Cell;

use windows::core::Result;

use crate::clock::{Stamp, date_text, time_text, utc_ticks};
use crate::config::{MonitorMode, VigilConfig};
use crate::film::Picture;
use crate::home::Home;
use crate::paint::{Font, Frame, Paint, Rect};
use crate::scene::{OpenPicture, out, picture, sooner};
use crate::theme::{Palette, Rgb};

/// How dark it is behind words that couldn't be read otherwise.
pub(crate) const SHADE: f32 = 184.0 / 255.0;
pub(crate) const WIDEST_HEADLINE: f32 = 1240.0;

pub(crate) fn headline(config: &VigilConfig) -> &str {
    config.alarm_headline.as_deref().unwrap_or("ACCESS DENIED")
}

/// What fills a monitor during the alarm: a color or the owner's picture, flashing or not, and on the monitors without the prompt
/// maybe the words. A picture that won't open leaves the color.
#[derive(Clone)]
pub(crate) struct Backdrop {
    config: VigilConfig,
    palette: Palette,
    picture: Option<Picture>,
    needs_panel: bool,
    words: bool,
    number: String,
    start: f64,
    /// The last time it lit up, and what color it had then.
    hit: Option<(f64, Rgb)>,
    /// Which of the two colors is up.
    second: bool,
    /// The second of two flashes in a second.
    half: Option<f64>,
    settled: bool,
}

const APPEARS: f64 = 180.0;
const TURNS: f64 = 90.0;

impl Backdrop {
    /// `words`: the headline and the seconds as well.
    pub(crate) fn new(home: &Home, config: &VigilConfig, words: bool, open: OpenPicture<'_>, now: f64) -> Self {
        let picture = picture(home, config.alarm_picture.as_deref(), "alarm picture", open);
        Self {
            palette: Palette::of(config),
            needs_panel: Palette::needs_panel(config, picture.is_some()),
            config: config.clone(),
            picture,
            words,
            number: String::new(),
            start: now,
            hit: None,
            second: false,
            half: None,
            settled: false,
        }
    }

    /// White words can't be read straight off this alarm.
    pub(crate) fn needs_panel(&self) -> bool {
        self.needs_panel
    }

    /// What it is without a picture and without flashing.
    pub(crate) fn color(&self) -> Rgb {
        self.palette.alarm
    }

    /// A second of the countdown has gone by.
    pub(crate) fn second(&mut self, left: i32, now: f64) {
        self.number = if left > 0 { left.to_string() } else { String::new() };
        if !self.config.alarm_flash || self.settled {
            return;
        }
        self.light_up(now);
        self.half = (self.config.flashes_per_second > 1).then_some(now + 500.0);
    }

    fn light_up(&mut self, now: f64) {
        let was = self.fill(now);
        self.second = !self.second;
        self.hit = Some((now, was));
    }

    /// No more flashing. Dark enough for white words, whatever it looks like.
    pub(crate) fn settle(&mut self) {
        (self.half, self.hit, self.settled) = (None, None, true);
        if let Some(picture) = &self.picture {
            picture.rest(true);
        }
    }

    pub(crate) fn pass(&mut self, now: f64) {
        if self.half.is_some_and(|half| now >= half) {
            self.half = None;
            self.light_up(now);
        }
    }

    /// See `Stage::next`.
    pub(crate) fn next(&self, now: f64) -> Option<f64> {
        let lasts = if self.config.flash_color.is_some() && !self.on_picture() { TURNS } else { self.fades() };
        let moving = now < self.start + APPEARS || self.hit.is_some_and(|(at, _)| now < at + lasts);
        sooner(moving.then_some(now), self.half)
    }

    fn on_picture(&self) -> bool {
        self.picture.as_ref().is_some_and(|picture| !picture.failed())
    }

    fn fades(&self) -> f64 {
        if self.config.flashes_per_second > 1 { 400.0 } else { 650.0 }
    }

    /// Which of the two colors is up, for an owner who picked a second one.
    fn turn(&self) -> Rgb {
        if self.second { self.palette.alarm_hot } else { self.palette.alarm }
    }

    /// The color, without a picture.
    fn fill(&self, now: f64) -> Rgb {
        let Some((at, was)) = self.hit else { return self.palette.alarm };
        if self.config.flash_color.is_some() {
            was.mix(self.turn(), ((now - at) / TURNS).clamp(0.0, 1.0))
        } else {
            self.palette.alarm_hot.mix(self.palette.alarm, out((now - at) / self.fades()))
        }
    }

    /// Over the whole monitor. `under` is what's there before it has fully appeared.
    pub(crate) fn draw(&self, paint: &Paint<'_>, now: f64, under: Rgb) -> Result<()> {
        paint.plain();
        let all = paint.all();
        if self.on_picture() {
            paint.fill(all, self.palette.alarm, 1.0);
            if let Some(picture) = &self.picture {
                picture.draw(paint, all);
            }
            if let Some((at, _)) = self.hit {
                let color = if self.config.flash_color.is_some() { self.turn() } else { self.palette.alarm };
                paint.fill(all, color, 0.7 * (1.0 - out((now - at) / self.fades()) as f32));
            }
        } else {
            paint.fill(all, self.fill(now), 1.0);
        }
        if self.settled && self.needs_panel {
            paint.fill(all, Rgb::BLACK, SHADE);
        }
        if self.words && !self.settled {
            self.draw_words(paint)?;
        }
        paint.plain();
        paint.fill(all, under, 1.0 - ((now - self.start) / APPEARS).clamp(0.0, 1.0) as f32);
        Ok(())
    }

    fn draw_words(&self, paint: &Paint<'_>) -> Result<()> {
        let frame = Frame::fit(paint, 1600.0, 900.0);
        let headline = paint.fonts.line(headline(&self.config), Font::Display, 72.0)?;
        let smaller = (WIDEST_HEADLINE / headline.width).min(1.0);
        let (wide, high) = (headline.width * smaller, headline.height * smaller);
        let number = if self.config.alarm_number { Some(paint.fonts.line(&self.number, Font::Display, 150.0)?) } else { None };
        // Room for the number even at zero, when there is none, so that nothing jumps.
        let (number_wide, number_high) = number.as_ref().map_or((0.0, 0.0), |words| (words.width, words.height));
        let (width, height) = (wide.max(number_wide), high + number_high);
        let (x, y) = ((1600.0 - width) / 2.0, (900.0 - height) / 2.0);
        paint.frame(frame);
        if self.needs_panel {
            paint.fill_rounded(Rect::new(x - 56.0, y - 32.0, width + 112.0, height + 64.0), 3.0, Rgb::BLACK, SHADE);
        }
        if let Some(words) = &number {
            paint.words(words, (1600.0 - words.width) / 2.0, y + high, Rgb::WHITE, 1.0);
        }
        paint.frame(frame.at((1600.0 - wide) / 2.0, y, smaller));
        paint.words(&headline, 0.0, 0.0, Rgb::WHITE, 1.0);
        Ok(())
    }
}

/// What a covered monitor shows while nobody's there, for an owner who wants more than black: a dim clock with their note, or a
/// picture.
#[derive(Clone)]
pub(crate) enum Idle {
    Clock(Box<IdleClock>),
    Picture(Picture),
}

#[derive(Clone)]
pub(crate) struct IdleClock {
    config: VigilConfig,
    time: String,
    date: String,
    minute: Option<u16>,
    place: (f32, f32),
}

const DIM: Rgb = Rgb(0x8C, 0x8C, 0x8C);

impl Idle {
    /// `None` if this monitor is simply black.
    pub(crate) fn new(home: &Home, config: &VigilConfig, mode: MonitorMode, open: OpenPicture<'_>) -> Option<Self> {
        match mode {
            MonitorMode::Clock => {
                let clock = IdleClock { config: config.clone(), time: String::new(), date: String::new(), minute: None, place: (0.0, 0.0) };
                let mut idle = Self::Clock(Box::new(clock));
                idle.clock(Stamp::now());
                Some(idle)
            }
            MonitorMode::Picture => picture(home, config.idle_picture.as_deref(), "idle picture", open).map(Self::Picture),
            _ => None,
        }
    }

    /// True if the time has changed.
    pub(crate) fn clock(&mut self, now: Stamp) -> bool {
        let Self::Clock(clock) = self else { return false };
        let (time, date) = (time_text(&clock.config, now), date_text(now));
        let changed = time != clock.time || date != clock.date;
        (clock.time, clock.date) = (time, date);
        if clock.minute != Some(now.minute) {
            // A little to one side or the other every minute, so nothing burns in.
            clock.minute = Some(now.minute);
            clock.place = (wander(120), wander(90));
        }
        changed
    }

    /// In the middle, for a picture of it.
    pub(crate) fn hold_still(&mut self) {
        if let Self::Clock(clock) = self {
            clock.place = (0.0, 0.0);
        }
    }

    pub(crate) fn draw(&self, paint: &Paint<'_>) -> Result<()> {
        paint.plain();
        paint.clear(Rgb::BLACK);
        match self {
            Self::Picture(picture) => {
                if !picture.failed() {
                    picture.draw(paint, paint.all());
                }
                Ok(())
            }
            Self::Clock(clock) => clock.draw(paint),
        }
    }
}

impl IdleClock {
    fn draw(&self, paint: &Paint<'_>) -> Result<()> {
        let mut lines =
            vec![(paint.fonts.line(&self.time, Font::Display, 170.0)?, 0.0), (paint.fonts.line(&self.date, Font::Ui, 26.0)?, 0.0)];
        if let Some(note) = &self.config.note {
            lines.push((paint.fonts.lines(note, Font::Display, 44.0, 1300.0, true)?, 56.0));
        }
        let height: f32 = lines.iter().map(|(words, over)| words.height + over).sum();
        paint.frame(Frame::fit(paint, 1600.0, 900.0).at(self.place.0, self.place.1, 1.0));
        let mut y = (900.0 - height) / 2.0;
        for (words, over) in &lines {
            y += over;
            paint.words(words, (1600.0 - words.width) / 2.0, y, DIM, 1.0);
            y += words.height;
        }
        Ok(())
    }
}

/// Anything up to this much either way.
fn wander(most: u32) -> f32 {
    thread_local!(static LAST: Cell<u64> = Cell::new(utc_ticks() | 1));
    let next = LAST.with(|last| {
        let mut x = last.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        last.set(x);
        x
    });
    ((next >> 16) % u64::from(2 * most + 1)) as f32 - most as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    const OPEN: OpenPicture<'static> = &|file, _| Picture::still(&file);

    #[test]
    fn a_flash_a_second_or_two() {
        let home = Scratch::new();
        let mut config = VigilConfig::default();
        let red = Palette::of(&config);
        let mut one = Backdrop::new(&home, &config, true, OPEN, 0.0);
        assert_eq!(one.next(100.0), Some(100.0), "appearing");
        assert_eq!(one.next(200.0), None);
        one.second(9, 1000.0);
        assert_eq!((one.fill(1000.0), one.fill(1650.0), one.number.as_str()), (red.alarm_hot, red.alarm, "9"));
        assert_eq!(one.next(1700.0), None);
        one.second(0, 2000.0);
        assert_eq!(one.number, "");
        one.settle();
        assert_eq!(one.fill(2000.0), red.alarm);
        one.second(5, 3000.0);
        assert_eq!(one.next(3000.0), None, "no more flashing");

        config.flashes_per_second = 2;
        config.flash_color = Some("#0000FF".into());
        let mut two = Backdrop::new(&home, &config, false, OPEN, 0.0);
        two.second(9, 1000.0);
        assert_eq!(two.fill(1090.0), Rgb(0, 0, 255));
        assert_eq!(two.next(1200.0), Some(1500.0));
        two.pass(1500.0);
        assert_eq!((two.fill(1500.0), two.fill(1600.0)), (Rgb(0, 0, 255), red.alarm));
        assert_eq!(two.next(1700.0), None);

        config.alarm_flash = false;
        let mut still = Backdrop::new(&home, &config, false, OPEN, 0.0);
        still.second(9, 1000.0);
        assert_eq!(still.next(1000.0), None);
    }

    #[test]
    fn the_idle_clock_wanders() {
        let home = Scratch::new();
        let config = VigilConfig::default();
        let mut idle = Idle::new(&home, &config, MonitorMode::Clock, OPEN).unwrap();
        let mut seen = Vec::new();
        for minute in 0..30 {
            idle.clock(Stamp { minute, ..Stamp::now() });
            let Idle::Clock(clock) = &idle else { unreachable!() };
            assert!(clock.place.0.abs() <= 120.0 && clock.place.1.abs() <= 90.0);
            seen.push(clock.place);
        }
        seen.dedup();
        assert!(seen.len() > 20);
        assert!(Idle::new(&home, &config, MonitorMode::Picture, OPEN).is_none(), "there's no picture");
        assert!(Idle::new(&home, &config, MonitorMode::PowerOff, OPEN).is_none());
    }
}

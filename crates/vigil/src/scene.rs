//! The monitor with the prompt: a flat board with the clock and the PIN box, the red countdown, and the last words.
//!
//! A scene knows what it looks like at any moment; somebody else keeps the time and the windows. Times are in milliseconds, on
//! whatever clock the caller uses.

use std::path::PathBuf;

use windows::Win32::Foundation::RECT;
use windows::core::Result;

use crate::backdrop::{Backdrop, Idle, SHADE, WIDEST_HEADLINE, headline};
use crate::canvas::Plainly;
use crate::clock::{Stamp, date_text, time_text};
use crate::config::{ClockPlace, Credential, ExpiryAction, VigilConfig};
use crate::displays::Area;
use crate::film::Picture;
use crate::home::Home;
use crate::paint::{Font, Frame, Paint, Rect};
use crate::theme::{Palette, Rgb};

/// Opens one of the owner's pictures, given what it's for.
pub(crate) type OpenPicture<'a> = &'a dyn Fn(PathBuf, &'static str) -> Picture;

pub(crate) fn picture(home: &Home, name: Option<&str>, what: &'static str, open: OpenPicture<'_>) -> Option<Picture> {
    home.picture(name).map(|file| open(file, what))
}

/// Fast at first, then slower and slower.
pub(crate) fn out(t: f64) -> f64 {
    (1.0 - (-5.0 * t.clamp(0.0, 1.0)).exp()) / (1.0 - (-5.0f64).exp())
}

/// The earlier of two moments something has to be drawn again.
pub(crate) fn sooner(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (one, None) | (None, one) => one,
    }
}

/// Something on its way from one value to another.
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f64,
    to: f64,
    start: f64,
    lasts: f64,
}

impl Fade {
    const fn at_rest(value: f64) -> Self {
        Self { from: value, to: value, start: 0.0, lasts: 0.0 }
    }

    fn at(&self, now: f64) -> f64 {
        if self.over(now) { self.to } else { self.from + (self.to - self.from) * out((now - self.start) / self.lasts) }
    }

    fn over(&self, now: f64) -> bool {
        now >= self.start + self.lasts
    }

    /// From wherever it is now.
    fn turn(&mut self, to: f64, lasts: f64, now: f64) {
        *self = Self { from: self.at(now), to, start: now, lasts };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Board {
    Prompt,
    Alarm,
    Final,
}

/// What the alarm starts with.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Alarm {
    pub(crate) seconds: i32,
    pub(crate) alerted: bool,
    pub(crate) recording: bool,
    /// The owner is only trying it.
    pub(crate) trying: bool,
}

#[derive(Clone)]
pub(crate) struct Stage {
    config: VigilConfig,
    palette: Palette,
    frame: (f32, f32),
    board: Board,
    behind: Option<Picture>,
    backdrop: Option<Backdrop>,
    visible: bool,
    shown: Fade,
    /// The lock-in goes dark by itself at this time.
    until: Option<f64>,
    /// Someone wants to know when it's dark.
    leaving: bool,
    note: bool,
    slot: bool,
    entered: usize,
    hint: String,
    wrong: bool,
    caps: bool,
    count: Option<i32>,
    lines: [String; 3],
    /// The first line says something else until then.
    line_until: Option<f64>,
    time: String,
    date: String,
}

const CAPS: &str = "Caps Lock is on";

/// The box: as wide as the lines under it, which start at its left edge.
const SLOT: f32 = 280.0;
const BOX: Rect = Rect::new(0.0, 0.0, SLOT, 30.0);
const BOX_RADIUS: f32 = 1.25;
const BORDER: f32 = 0.625;

fn secret(config: &VigilConfig) -> &'static str {
    if config.credential == Credential::Password { "password" } else { "PIN" }
}

/// What the alarm says has been done.
pub(crate) fn tells(config: &VigilConfig, alerted: bool, recording: bool) -> &'static str {
    match (alerted, recording) {
        _ if !config.alarm_tells => "",
        (true, true) => "owner alerted · camera recording",
        (true, false) => "owner alerted",
        (false, true) => "camera recording",
        (false, false) => "",
    }
}

/// What the alarm says will happen, unless the owner has something else to say.
pub(crate) fn at_zero(config: &VigilConfig) -> String {
    match config.expiry {
        ExpiryAction::ShutDown => "at 0: this PC shuts down".to_owned(),
        ExpiryAction::SignOut => "at 0: Windows signs out".to_owned(),
        ExpiryAction::LockWindows => "at 0: Windows locks".to_owned(),
        ExpiryAction::KeepAlarm => format!("stops with the right {}", secret(config)),
    }
}

fn last_words(config: &VigilConfig) -> &'static str {
    if config.expiry == ExpiryAction::SignOut { "Signing out" } else { "Shutting down" }
}

impl Stage {
    pub(crate) fn new(home: &Home, config: &VigilConfig, open: OpenPicture<'_>) -> Self {
        let mut stage = Self {
            config: config.clone(),
            palette: Palette::of(config),
            frame: (1600.0, 900.0),
            board: Board::Prompt,
            behind: picture(home, config.backdrop.as_deref(), "lock screen picture", open),
            backdrop: None,
            visible: false,
            shown: Fade::at_rest(0.0),
            until: None,
            leaving: false,
            note: false,
            slot: true,
            entered: 0,
            hint: String::new(),
            wrong: false,
            caps: false,
            count: None,
            lines: Default::default(),
            line_until: None,
            time: String::new(),
            date: String::new(),
        };
        stage.clock(Stamp::now());
        stage
    }

    /// The composition's size: smaller on a small monitor, so that the words don't shrink with it.
    fn frame_for(width: i32, height: i32) -> (f32, f32) {
        if width < 1600 || height < 900 { (1280.0, 720.0) } else { (1600.0, 900.0) }
    }

    pub(crate) fn fit(&mut self, width: i32, height: i32) {
        self.frame = Self::frame_for(width, height);
    }

    /// How much higher everything is than on the full frame.
    fn up(&self) -> f32 {
        (900.0 - self.frame.1) / 2.0
    }

    fn size(&self) -> f32 {
        self.config.text_size as f32 / 100.0
    }

    /// Where the PIN box and the lines under it are on this monitor, in pixels.
    pub(crate) fn pin_area(monitor: Area, config: &VigilConfig) -> Area {
        let (width, height) = (monitor.width, monitor.height);
        let (across, down) = Self::frame_for(width, height);
        let scale = (f64::from(width) / f64::from(across)).min(f64::from(height) / f64::from(down));
        let size = f64::from(config.text_size) / 100.0;
        let (x, y) = (f64::from(monitor.x) + f64::from(width) / 2.0, f64::from(monitor.y) + f64::from(height) / 2.0);
        let area = RECT {
            left: (x - 160.0 * scale * size) as i32,
            top: (y - 25.0 * scale) as i32,
            right: (x + 160.0 * scale * size) as i32,
            bottom: (y + 80.0 * scale * size) as i32,
        };
        area.into()
    }

    fn secret(&self) -> &'static str {
        secret(&self.config)
    }

    pub(crate) fn is_showing(&self, now: f64) -> bool {
        self.visible && self.shown.at(now) > 0.01
    }

    // ---- coming and going ----

    /// Says that it's locked, then goes dark.
    pub(crate) fn lock_in(&mut self, now: f64) {
        self.board = Board::Prompt;
        self.entered = 0;
        self.slot = false; // the box comes with the first touch
        self.note = true;
        self.see(true);
        self.shown.turn(1.0, 350.0, now);
        self.until = Some(now + 2400.0);
    }

    pub(crate) fn reveal(&mut self, now: f64) {
        self.until = None;
        self.leaving = false;
        self.note = false;
        self.slot = true;
        self.clock(Stamp::now());
        if self.board == Board::Prompt {
            self.set_hint("");
        }
        self.see(true);
        self.shown.turn(1.0, 300.0, now);
    }

    pub(crate) fn conceal(&mut self, now: f64) {
        self.until = None;
        self.shown.turn(0.0, 700.0, now);
    }

    /// What moves in the background rests while nobody can see it.
    fn see(&mut self, visible: bool) {
        self.visible = visible;
        if let Some(behind) = &self.behind {
            behind.rest(!visible);
        }
    }

    /// Black at once.
    pub(crate) fn blackout(&mut self) {
        self.until = None;
        self.leaving = false;
        self.shown = Fade::at_rest(0.0);
        self.see(false);
    }

    pub(crate) fn dissolve(&mut self, now: f64) {
        self.until = None;
        self.shown.turn(0.0, 200.0, now);
    }

    /// Lets time pass. True once, when the lock-in has gone dark by itself.
    pub(crate) fn pass(&mut self, now: f64) -> bool {
        if self.until.is_some_and(|until| now >= until) {
            self.conceal(now);
            self.leaving = true;
        }
        if self.line_until.is_some_and(|until| now >= until) {
            self.line_until = None;
            self.lines[0] = self.denied();
        }
        if let Some(backdrop) = &mut self.backdrop {
            backdrop.pass(now);
        }
        if self.visible && self.shown.to == 0.0 && self.shown.over(now) {
            self.see(false);
            return std::mem::take(&mut self.leaving);
        }
        false
    }

    /// When it looks different again: now, while something moves. `None`: not until somebody changes it.
    pub(crate) fn next(&self, now: f64) -> Option<f64> {
        let mut next = sooner(self.until, self.line_until);
        if self.visible {
            let still = self.shown.over(now);
            next = sooner(next, (!still).then_some(now));
            next = sooner(next, self.backdrop.as_ref().and_then(|backdrop| backdrop.next(now)));
        }
        next
    }

    // ---- the box ----

    pub(crate) fn set_entered(&mut self, count: usize) {
        self.entered = if self.config.hide_typing { 0 } else { count };
    }

    pub(crate) fn set_hint(&mut self, text: &str) {
        self.wrong = false;
        text.clone_into(&mut self.hint);
    }

    /// Wrong, but not yet often enough for the countdown.
    pub(crate) fn wrong(&mut self, left: i32) {
        self.wrong = true;
        self.hint = format!("Wrong {}. {left} {} left.", self.secret(), if left == 1 { "try" } else { "tries" });
    }

    /// For passwords, where it matters.
    pub(crate) fn set_caps(&mut self, on: bool) {
        if self.caps != on {
            self.caps = on;
            if self.board == Board::Alarm {
                self.line_until = None;
                self.lines[0] = self.denied();
            }
        }
        if self.board != Board::Prompt {
            return;
        }
        if on && self.hint.is_empty() {
            self.set_hint(CAPS);
        } else if !on && self.hint == CAPS {
            self.set_hint("");
        }
    }

    /// The PIN couldn't be checked. That's no reason for an alarm, and there's still the Windows password.
    pub(crate) fn check_unavailable(&mut self, now: f64) {
        let words = self.config.credential == Credential::Password;
        if self.board == Board::Alarm {
            self.say(if words { "PASSWORD CHECK UNAVAILABLE" } else { "PIN CHECK UNAVAILABLE" }, now + 2400.0);
        } else {
            self.set_hint(if words { "Password check unavailable. Use Ctrl+Alt+Del." } else { "PIN check unavailable. Use Ctrl+Alt+Del." });
        }
    }

    // ---- the alarm ----

    fn denied(&self) -> String {
        let caps = if self.caps { "CAPS LOCK IS ON" } else { "" };
        let headline = if self.config.alarm_big_headline { "" } else { headline(&self.config) };
        [caps, headline].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
    }

    fn say(&mut self, text: &str, until: f64) {
        text.clone_into(&mut self.lines[0]);
        self.line_until = Some(until);
    }

    /// Too many wrong tries: the alarm fills the monitor, and stays.
    pub(crate) fn alarm(&mut self, home: &Home, about: Alarm, open: OpenPicture<'_>, now: f64) {
        self.board = Board::Alarm;
        self.behind = None;
        self.note = false;
        self.entered = 0;
        self.backdrop = Some(Backdrop::new(home, &self.config, false, open, now));
        self.count = Some(about.seconds);
        self.line_until = None;
        let tells = if about.trying { "Only trying it. Esc ends it." } else { tells(&self.config, about.alerted, about.recording) };
        let zero = self.config.alarm_message.clone().unwrap_or_else(|| at_zero(&self.config));
        self.lines = [self.denied(), tells.to_owned(), zero];
    }

    pub(crate) fn set_count(&mut self, seconds: i32) {
        if self.board != Board::Alarm || self.count.is_none_or(|count| count == seconds) {
            return;
        }
        self.count = Some(seconds);
    }

    /// The countdown is over, and the alarm simply carries on.
    pub(crate) fn expired(&mut self) {
        self.count = None;
    }

    /// Every second of the alarm.
    pub(crate) fn second(&mut self, left: i32, now: f64) {
        if let Some(backdrop) = &mut self.backdrop {
            backdrop.second(left, now);
        }
    }

    pub(crate) fn wrong_again(&mut self, now: f64) {
        let own = self.config.alarm_headline.is_some();
        let text = if own { format!("Wrong {}", self.secret()) } else { "ACCESS DENIED (again)".to_owned() };
        self.say(&text, now + 1600.0);
    }

    /// The last thing it shows.
    pub(crate) fn finish(&mut self) {
        self.board = Board::Final;
        self.count = None;
        self.line_until = None;
        if let Some(backdrop) = &mut self.backdrop {
            backdrop.settle();
        }
    }

    /// True if the time has changed.
    pub(crate) fn clock(&mut self, now: Stamp) -> bool {
        let (time, date) = (time_text(&self.config, now), date_text(now));
        let changed = time != self.time || date != self.date;
        (self.time, self.date) = (time, date);
        changed
    }

    // ---- drawing ----

    /// The same in words, for when there's nothing better to draw with.
    pub(crate) fn plainly(&self) -> Plainly {
        let typed = "● ".repeat(self.entered.min(19));
        let (board, lines) = match self.board {
            Board::Prompt => {
                let ask = if self.entered > 0 { typed } else { format!("Enter {}", self.secret()) };
                (self.palette.board, vec![if self.slot { ask } else { "Locked.".to_owned() }, self.hint.clone()])
            }
            Board::Alarm => {
                let count = self.count.map(|count| count.to_string()).unwrap_or_default();
                (self.palette.alarm, [vec![count], self.lines.to_vec(), vec![typed]].concat())
            }
            Board::Final => (self.palette.alarm, vec![last_words(&self.config).to_owned()]),
        };
        Plainly { board, text: lines.into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n") }
    }

    /// `under`: what this monitor shows while nobody's there, if it isn't black.
    pub(crate) fn draw(&self, paint: &Paint<'_>, now: f64, under: Option<&Idle>) -> Result<()> {
        let shown = if self.is_showing(now) { self.shown.at(now) as f32 } else { 0.0 };
        if shown >= 1.0 {
            return self.draw_board(paint, now);
        }
        match under {
            Some(idle) => {
                idle.draw(paint)?;
                if shown > 0.0 { paint.faint(shown, || self.draw_board(paint, now)) } else { Ok(()) }
            }
            None if shown > 0.0 => {
                self.draw_board(paint, now)?;
                paint.plain();
                paint.fill(paint.all(), Rgb::BLACK, 1.0 - shown);
                Ok(())
            }
            None => {
                paint.clear(Rgb::BLACK);
                Ok(())
            }
        }
    }

    fn draw_board(&self, paint: &Paint<'_>, now: f64) -> Result<()> {
        paint.plain();
        paint.fill(paint.all(), self.palette.board, 1.0);
        if let Some(behind) = &self.behind
            && !behind.failed()
            && behind.draw(paint, paint.all())
        {
            paint.fill(paint.all(), Rgb::BLACK, self.config.backdrop_dim as f32 / 100.0);
        }
        if let Some(backdrop) = &self.backdrop {
            backdrop.draw(paint, now, self.palette.board)?;
        }
        let frame = Frame::fit(paint, self.frame.0, self.frame.1);
        match self.board {
            Board::Prompt => self.draw_prompt(paint, frame),
            Board::Alarm => self.draw_alarm(paint, frame),
            Board::Final => self.draw_final(paint, frame),
        }
    }

    fn on_picture(&self) -> bool {
        self.behind.as_ref().is_some_and(|behind| !behind.failed())
    }

    fn draw_prompt(&self, paint: &Paint<'_>, frame: Frame) -> Result<()> {
        let (up, size, shadow) = (self.up(), self.size(), self.on_picture());
        let quiet = if shadow { self.palette.ink_bright } else { self.palette.ink_muted };
        let note = match &self.config.note {
            Some(note) => Some(paint.fonts.lines(note, Font::Display, 24.0, (self.frame.0 / size).min(900.0), true)?),
            None => None,
        };
        let clock_ends = self.draw_clock(paint, frame, note.as_ref().map_or(0.0, |words| words.height * size))?;
        if let Some(words) = &note {
            // Large words on a small monitor can leave it less room than it wants.
            let room = (self.note_ends() - clock_ends) / words.height;
            let size = size.min(room.max(0.1));
            paint.frame(frame.at((self.frame.0 - words.width * size) / 2.0, self.note_ends() - words.height * size, size));
            paint.words_over(words, 0.0, 0.0, self.palette.ink, shadow);
        }
        if self.note {
            let words = paint.fonts.line("Locked. Everything keeps running.", Font::Ui, 10.5)?;
            paint.frame(frame.at((self.frame.0 - words.width * size) / 2.0, 447.0 - up, size));
            paint.words_over(&words, 0.0, 0.0, quiet, shadow);
        }
        if self.slot {
            paint.frame(frame.at((self.frame.0 - SLOT * size) / 2.0, 440.0 - up, size));
            paint.fill_rounded(BOX.inside(BORDER), BOX_RADIUS - BORDER, self.palette.input, 1.0);
            paint.outline(BOX, BOX_RADIUS, BORDER, self.palette.accent);
            self.draw_entered(paint, self.palette.ink_muted, 1.0, self.palette.ink)?;
            if !self.hint.is_empty() {
                let color = if self.wrong { self.palette.error_text } else { quiet };
                paint.words_over(&paint.fonts.line(&self.hint, Font::Ui, 10.5)?, 0.0, 40.0, color, shadow);
            }
        }
        Ok(())
    }

    /// The owner's note ends here, above the box.
    fn note_ends(&self) -> f32 {
        400.0 - self.up()
    }

    /// Gives how far down it reaches, if it's over the note, which is this high.
    fn draw_clock(&self, paint: &Paint<'_>, frame: Frame, note: f32) -> Result<f32> {
        let (center, size, shadow) = (self.config.clock_place == ClockPlace::Center, self.size(), self.on_picture());
        let quiet = if shadow { self.palette.ink_bright } else { self.palette.ink_muted };
        // Each with the space over it, and to its left.
        let mut lines = Vec::new();
        if self.config.show_clock {
            lines.push((paint.fonts.line(&self.time, Font::Display, 80.0)?, self.palette.ink, 0.0, 0.0));
        }
        if self.config.show_date {
            lines.push((paint.fonts.line(&self.date, Font::Ui, 13.5)?, quiet, 4.0, 4.0));
        }
        if self.config.keep_awake && !center {
            lines.push((paint.fonts.line("awake", Font::Code, 10.0)?, self.palette.accent, 12.0, 4.0));
        }
        let height = size * lines.iter().map(|(words, _, over, _)| words.height + over).sum::<f32>();
        let (place, ends) = if center {
            // Higher, if the note needs the room.
            let top = (120.0 - self.up() * 0.6).min(self.note_ends() - note - height).max(0.0);
            (frame.at(self.frame.0 / 2.0, top, size), if lines.is_empty() { 0.0 } else { top + height })
        } else {
            (frame.at(96.0, self.frame.1 - 88.0 - height, size), 0.0)
        };
        paint.frame(place);
        let mut y = 0.0;
        for (words, color, over, left) in lines {
            y += over;
            paint.words_over(&words, if center { (left - words.width) / 2.0 } else { left }, y, color, shadow);
            y += words.height;
        }
        Ok(ends)
    }

    /// What's in the box: what to type, or a dot for each character.
    fn draw_entered(&self, paint: &Paint<'_>, quiet: Rgb, alpha: f32, ink: Rgb) -> Result<()> {
        let left = BORDER + 10.0;
        if self.entered == 0 {
            let text = if self.config.credential == Credential::Password { "Enter password" } else { "Enter PIN" };
            let words = paint.fonts.line(text, Font::Ui, 11.5)?;
            paint.words(&words, left, (BOX.height - words.height) / 2.0, quiet, alpha);
        } else {
            // All the box has room for.
            let dots = vec!["●"; self.entered.min(19)].join(" ");
            let words = paint.fonts.line(&dots, Font::Code, 12.0)?;
            paint.words(&words, left, (BOX.height - words.height) / 2.0, ink, 1.0);
        }
        Ok(())
    }

    fn draw_alarm(&self, paint: &Paint<'_>, frame: Frame) -> Result<()> {
        let (up, size, white) = (self.up(), self.size(), self.palette.ink_bright);
        let (number, big) = (self.config.alarm_number, self.config.alarm_big_headline);
        let top = match (big, number) {
            (true, true) => 128.0,
            (true, false) => 300.0,
            (false, true) => 226.0,
            (false, false) => 412.0,
        };
        let headline = paint.fonts.line(headline(&self.config), Font::Display, 72.0)?;
        paint.frame(frame);
        if self.backdrop.as_ref().is_some_and(Backdrop::needs_panel) {
            let width = (280.0 * size + 100.0).max(if big { headline.width.min(WIDEST_HEADLINE) + 112.0 } else { 0.0 });
            let over = top - 32.0;
            let panel = Rect::new((self.frame.0 - width) / 2.0, over - up, width, 440.0 + 140.0 * size - over);
            paint.fill_rounded(panel, 3.0, Rgb::BLACK, SHADE);
        }
        if let Some(count) = self.count.filter(|_| number) {
            let words = paint.fonts.line(&count.to_string(), Font::Display, 150.0)?;
            paint.words(&words, (self.frame.0 - words.width) / 2.0, 231.0 - up, white, 1.0);
        }
        if big {
            let smaller = (WIDEST_HEADLINE / headline.width).min(1.0);
            paint.frame(frame.at((self.frame.0 - headline.width * smaller) / 2.0, top - up, smaller));
            paint.words(&headline, 0.0, 0.0, white, 1.0);
        }
        paint.frame(frame.at((self.frame.0 - SLOT * size) / 2.0, 440.0 - up, size));
        paint.fill_rounded(BOX.inside(BORDER), BOX_RADIUS - BORDER, Rgb::BLACK, 64.0 / 255.0);
        paint.outline(BOX, BOX_RADIUS, BORDER, white);
        self.draw_entered(paint, white, 0.8, white)?;
        let mut y = 40.0;
        for (index, (points, over)) in [(12.0, 0.0), (10.0, 8.0), (10.0, 4.0)].into_iter().enumerate() {
            let text = &self.lines[index];
            if index < 2 && text.is_empty() {
                continue;
            }
            let wraps = index == 0 || index == 2 && self.config.alarm_message.is_some();
            let words = if wraps {
                paint.fonts.lines(text, Font::Code, points, SLOT, false)?
            } else {
                paint.fonts.line(text, Font::Code, points)?
            };
            y += over;
            paint.words(&words, 0.0, y, white, 1.0);
            y += words.height;
        }
        Ok(())
    }

    fn draw_final(&self, paint: &Paint<'_>, frame: Frame) -> Result<()> {
        let words = paint.fonts.line(last_words(&self.config), Font::Display, 40.0)?;
        paint.frame(frame);
        paint.words(&words, (self.frame.0 - words.width) / 2.0, (self.frame.1 - words.height) / 2.0, self.palette.ink_bright, 1.0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    const OPEN: OpenPicture<'static> = &|file, _| Picture::still(&file);

    fn stage(home: &Home, config: &VigilConfig) -> Stage {
        Stage::new(home, config, OPEN)
    }

    #[test]
    fn the_lock_in_goes_dark_by_itself_unless_someone_is_there() {
        let home = Scratch::new();
        let mut stage = stage(&home, &VigilConfig::default());
        assert!(!stage.is_showing(0.0));
        stage.lock_in(0.0);
        assert!(!stage.pass(100.0) && stage.is_showing(100.0));
        assert_eq!(stage.next(100.0), Some(100.0));
        assert_eq!(stage.next(1000.0), Some(2400.0));
        assert!(!stage.pass(2400.0));
        assert!(!stage.pass(3000.0));
        assert!(stage.pass(3101.0), "dark");
        assert!(!stage.pass(3102.0), "said once");
        assert!(!stage.is_showing(3102.0));
        assert_eq!(stage.next(3102.0), None);

        stage.lock_in(10_000.0);
        stage.pass(12_500.0);
        stage.reveal(12_600.0); // while it was fading
        assert!(!stage.pass(20_000.0));
        assert!(stage.is_showing(20_000.0) && stage.slot && !stage.note);
        stage.conceal(20_000.0);
        assert!(!stage.pass(20_800.0), "only the lock-in is waited for");
        assert!(!stage.is_showing(20_800.0));
    }

    #[test]
    fn fades_start_from_where_they_are() {
        let mut fade = Fade::at_rest(0.0);
        fade.turn(1.0, 300.0, 0.0);
        assert!((fade.at(150.0) - 0.924).abs() < 0.001);
        fade.turn(0.0, 700.0, 150.0);
        assert!((fade.at(150.0) - 0.924).abs() < 0.001);
        assert_eq!(fade.at(850.0), 0.0);
    }

    #[test]
    fn the_hint_under_the_box() {
        let home = Scratch::new();
        let mut board = stage(&home, &VigilConfig::default());
        board.wrong(1);
        assert_eq!(board.hint, "Wrong PIN. 1 try left.");
        board.wrong(2);
        assert_eq!(board.hint, "Wrong PIN. 2 tries left.");
        board.set_caps(true);
        assert_eq!(board.hint, "Wrong PIN. 2 tries left.");
        board.set_hint("");
        board.set_caps(true);
        assert_eq!(board.hint, CAPS);
        board.set_caps(false);
        assert_eq!(board.hint, "");
        board.check_unavailable(0.0);
        assert_eq!(board.hint, "PIN check unavailable. Use Ctrl+Alt+Del.");
        let mut words = stage(&home, &VigilConfig { credential: Credential::Password, ..Default::default() });
        words.wrong(3);
        assert_eq!(words.hint, "Wrong password. 3 tries left.");
    }

    #[test]
    fn what_the_alarm_says() {
        let home = Scratch::new();
        let mut config = VigilConfig { expiry: ExpiryAction::ShutDown, credential: Credential::Password, ..Default::default() };
        let about = Alarm { seconds: 60, alerted: true, recording: true, trying: false };
        let mut board = stage(&home, &config);
        board.alarm(&home, about, OPEN, 0.0);
        assert_eq!(board.lines, ["ACCESS DENIED", "owner alerted · camera recording", "at 0: this PC shuts down"]);
        board.set_caps(true);
        assert_eq!(board.lines[0], "CAPS LOCK IS ON · ACCESS DENIED");
        board.wrong_again(1000.0);
        assert_eq!(board.lines[0], "ACCESS DENIED (again)");
        board.pass(2600.0);
        assert_eq!(board.lines[0], "CAPS LOCK IS ON · ACCESS DENIED");
        board.check_unavailable(3000.0);
        assert_eq!(board.lines[0], "PASSWORD CHECK UNAVAILABLE");

        config.expiry = ExpiryAction::KeepAlarm;
        config.alarm_tells = false;
        config.alarm_big_headline = true;
        config.alarm_headline = Some("Hands off".into());
        let mut board = stage(&home, &config);
        board.alarm(&home, about, OPEN, 0.0);
        assert_eq!(board.lines, ["", "", "stops with the right password"]);
        board.wrong_again(0.0);
        assert_eq!(board.lines[0], "Wrong password");

        config.alarm_message = Some("Smile".into());
        let mut board = stage(&home, &config);
        board.alarm(&home, Alarm { trying: true, ..about }, OPEN, 0.0);
        assert_eq!(board.lines, ["", "Only trying it. Esc ends it.", "Smile"]);
        board.set_count(12);
        assert_eq!(board.count, Some(12));
        board.expired();
        board.set_count(11);
        assert_eq!(board.count, None, "it's over");
    }

    #[test]
    fn small_monitors_have_a_smaller_frame() {
        let config = VigilConfig::default();
        let full = Area { x: 0, y: 0, width: 1600, height: 900 };
        assert_eq!(Stage::pin_area(full, &config), Area { x: 640, y: 425, width: 320, height: 105 });
        let small = Area { x: 1600, y: 0, width: 1280, height: 720 };
        assert_eq!(Stage::pin_area(small, &config), Area { x: 2080, y: 335, width: 320, height: 105 });
        let large = VigilConfig { text_size: 150, ..config };
        assert_eq!(Stage::pin_area(full, &large), Area { x: 560, y: 425, width: 480, height: 145 });
    }
}

//! What the alarm sounds like: an alarm that loops, maybe a voice over a quieter alarm (which swells when it ends), and the last
//! seconds counted by beeps, by one of Windows' voices, or by a recording the screen follows. All of it can be the owner's own.
//! Anything missing or broken falls back to what's built in; with sound on, the alarm is never silent. The speakers go to the
//! owner's chosen level and back.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::config::{AlarmVoice, COUNTDOWN, CountSound, VigilConfig};
use crate::home::Home;
use crate::mf::{Com, Media};
use crate::sound::{self, CHANNELS, RATE, Source, Track, frames};
use crate::speech;
use crate::tones;
use crate::volume::{Speakers, Volume};
use crate::win::Event;

/// What to hear of the alarm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlarmParts {
    pub alarm: bool,
    pub voice: bool,
    pub count: bool,
}

impl AlarmParts {
    pub const ALL: Self = Self { alarm: true, voice: true, count: true };
    pub const ALARM: Self = Self { alarm: true, voice: false, count: false };
    pub const VOICE: Self = Self { alarm: false, voice: true, count: false };
    pub const COUNT: Self = Self { alarm: false, voice: false, count: true };
}

/// How loud the alarm is under a voice, by itself, and under the countdown.
const UNDER_VOICE: f32 = 0.6;
const FULL: f32 = 1.0;
const UNDER_COUNT: f32 = 0.8;
/// How long a rising alarm takes, and where it starts.
const RISE: f64 = 10.0;
const QUIET: f64 = 0.12;
/// However the voice goes, an alarm that waits for it starts by now.
const LONGEST_WAIT: f64 = 60.0;

/// When each number of a countdown is heard, in seconds, in order.
pub(crate) type Marks = Vec<(i32, f64)>;

/// One number a second, ending with zero this many seconds in.
fn even(zero: f64) -> Marks {
    (0..=zero.floor() as i32).rev().map(|number| (number, zero - f64::from(number))).collect()
}

/// A file beside a countdown recording can say exactly when each number is heard: `[[13, 0.08], [12, 1.10], ... [0, 13.85]]`.
/// `None` if there isn't one, or it makes no sense.
fn read_marks(home: &Home, file: &Path) -> Option<Marks> {
    let text = std::fs::read_to_string(file).ok()?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let Ok(read) = serde_json::from_str::<Vec<Vec<f64>>>(&text) else {
        home.log(format!("{name} unreadable; ignoring it."));
        return None;
    };
    let mut marks: Marks =
        read.iter().filter_map(|pair| if let [number, at] = pair[..] { Some((number as i32, at)) } else { None }).collect();
    marks.sort_by(|a, b| a.1.total_cmp(&b.1));
    // Has to count down to zero, inside the shortest countdown there can be.
    let most = COUNTDOWN.0;
    let good = marks.len() >= 2
        && marks.last().is_some_and(|&(number, at)| number == 0 && at < f64::from(most))
        && marks[0].0 < most
        && marks[0].1 >= 0.0
        && marks.is_sorted_by(|a, b| a.0 > b.0);
    if !good {
        home.log(format!("{name} doesn't count down to 0; ignoring it."));
    }
    good.then_some(marks)
}

enum Command {
    Count,
    Beep,
}

/// What the sound thread says about the countdown recording.
#[derive(Default)]
struct Heard {
    marks: Marks,
    count_started: bool,
    /// Seconds into it.
    position: f64,
    voice_length: Option<f64>,
    count_length: Option<f64>,
    ready: bool,
}

/// The alarm, from when it's started until it's dropped.
pub(crate) struct Siren {
    home: Home,
    heard: Arc<Mutex<Heard>>,
    commands: Option<Sender<Command>>,
    wake: Arc<Event>,
    done: Receiver<()>,
}

impl Siren {
    /// `None` if the owner wants no sound. `delay`: keep quiet first, if that's how the owner wants it. `speakers`: what to turn up.
    pub(crate) fn start(
        home: &Home,
        config: &VigilConfig,
        parts: AlarmParts,
        delay: bool,
        output: sound::Open,
        speakers: Arc<dyn Speakers>,
    ) -> Option<Self> {
        if !config.alarm_sound {
            return None;
        }
        let wake = match Event::new() {
            Ok(wake) => Arc::new(wake),
            Err(error) => {
                home.log(format!("Siren: {error}"));
                return None;
            }
        };
        let (count, marks) = if parts.count { recording(home, config) } else { (None, Marks::new()) };
        let heard = Arc::new(Mutex::new(Heard { marks, ..Default::default() }));
        let (commands, inbox) = channel();
        let (ended, done) = channel::<()>();
        let delay = if delay { config.alarm_delay } else { 0 };
        let (home_there, config_there, heard_there) = (home.clone(), config.clone(), heard.clone());
        let theirs = wake.clone();
        let spawned = crate::crew::call(move || {
            let _ended = ended; // goes when this does, however it goes
            let mut performance = Performance::new(home_there, config_there, parts, heard_there, speakers);
            performance.starts = frames(f64::from(delay));
            performance.run(count, &output, &inbox, &theirs);
        });
        if let Err(error) = spawned {
            home.log(format!("Siren: {error}"));
            return None;
        }
        let tone = config.alarm_clip.as_deref().unwrap_or(&config.alarm_tone);
        let later = if delay > 0 { format!("; in {delay} s") } else { String::new() };
        home.log(format!("Siren started ({tone}; voice {}; countdown {}{later}).", config.voice.word(), config.count_sound.word()));
        Some(Self { home: home.clone(), heard, commands: Some(commands), wake, done })
    }

    fn heard(&self) -> std::sync::MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
            self.wake.set();
        }
    }

    /// Where in the countdown recording zero is heard, so how long before zero it has to start. 0 when there isn't one.
    pub(crate) fn zero_at(&self) -> f64 {
        self.heard().marks.last().map_or(0.0, |mark| mark.1)
    }

    pub(crate) fn count_started(&self) -> bool {
        self.heard().count_started
    }

    /// Starts the countdown recording, if there is one.
    pub(crate) fn start_count(&self) {
        {
            let mut heard = self.heard();
            if heard.count_started || heard.marks.is_empty() {
                return;
            }
            heard.count_started = true;
        }
        self.tell(Command::Count);
    }

    /// One of the last ten seconds, when no recording counts them.
    pub(crate) fn beep(&self) {
        self.tell(Command::Beep);
    }

    /// The number the countdown recording is on right now, and how far into it that is. `None` until it's actually playing.
    pub(crate) fn number(&self) -> Option<(i32, f64)> {
        let heard = self.heard();
        if !heard.count_started || heard.position <= 0.02 {
            return None;
        }
        let first = heard.marks.first()?.0;
        let number = heard.marks.iter().rev().find(|mark| heard.position >= mark.1).map_or(first, |mark| mark.0);
        Some((number, heard.position))
    }

    /// How long the voice and the countdown last, in seconds, once they've been opened. Waits for that.
    pub(crate) fn lengths(&self, limit: Duration) -> (Option<f64>, Option<f64>) {
        let start = std::time::Instant::now();
        while start.elapsed() < limit && !self.heard().ready {
            std::thread::sleep(Duration::from_millis(10));
        }
        let heard = self.heard();
        (heard.voice_length, heard.count_length)
    }
}

impl Drop for Siren {
    fn drop(&mut self) {
        self.commands = None;
        self.wake.set();
        // It only has to let go of the speakers. A driver that hangs mustn't keep the owner out.
        let _ = self.done.recv_timeout(Duration::from_secs(2));
        self.home.log("Siren stopped.");
    }
}

/// The countdown recording these settings ask for, and when its numbers are heard.
fn recording(home: &Home, config: &VigilConfig) -> (Option<Source>, Marks) {
    let file = match config.count_sound {
        CountSound::Clip => home.sound(config.count_clip.as_deref()),
        CountSound::Spoken => speech::counted(home, config),
        CountSound::Beeps | CountSound::None => None,
    };
    let Some(file) = file else { return (None, Marks::new()) };
    let marks = match config.count_sound {
        CountSound::Clip => read_marks(home, &file.with_extension("json")).unwrap_or_else(|| even(config.count_clip_zero)),
        _ => even(f64::from(speech::COUNT_FROM)),
    };
    (Some(Source::File(file)), marks)
}

/// The alarm on its own thread, one bit of sound after another. Time is what has been played: in frames since the start.
struct Performance {
    home: Home,
    config: VigilConfig,
    parts: AlarmParts,
    heard: Arc<Mutex<Heard>>,
    volume: Volume,
    frame: u64,
    /// When it stops keeping quiet.
    starts: u64,
    sounding: bool,
    alarm: Option<Alarm>,
    voice: Option<Track>,
    /// When the voice says it again.
    voice_again: Option<u64>,
    count: Option<Track>,
    counting: bool,
    beep: Option<Track>,
    beeping: bool,
    /// How far the alarm steps back for a voice, where it's going, and how fast: per frame.
    level: f32,
    level_to: f32,
    level_step: f32,
    /// What it was last mixed at.
    alarm_volume: f32,
    /// When someone last looked at how loud the speakers are.
    held: u64,
}

struct Alarm {
    track: Track,
    playing: bool,
}

/// Mixed in bits this long, so that what changes does so smoothly.
const BIT: usize = RATE as usize / 100;

impl Performance {
    fn new(home: Home, config: VigilConfig, parts: AlarmParts, heard: Arc<Mutex<Heard>>, speakers: Arc<dyn Speakers>) -> Self {
        Self {
            volume: Volume::new(&home, speakers),
            home,
            config,
            parts,
            heard,
            frame: 0,
            starts: 0,
            sounding: false,
            alarm: None,
            voice: None,
            voice_again: None,
            count: None,
            counting: false,
            beep: None,
            beeping: false,
            level: FULL,
            level_to: FULL,
            level_step: 0.0,
            alarm_volume: 0.0,
            held: 0,
        }
    }

    fn run(mut self, count: Option<Source>, output: &sound::Open, inbox: &Receiver<Command>, wake: &Event) {
        let _com = Com::start(); // the speakers need it, whether there's Media Foundation or not
        let media = Media::start();
        if let Err(error) = &media {
            self.home.log(format!("Siren: {}", error.message().trim()));
        }
        let media = media.ok();
        // Opened first, so it starts on cue.
        self.load_count(media.as_ref(), count);
        let mut output = output();
        let mut mixed = Vec::new();
        loop {
            loop {
                match inbox.try_recv() {
                    Ok(command) => self.obey(command),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.volume.restore();
                        return;
                    }
                }
            }
            let room = output.room() / BIT * BIT;
            for _ in 0..room / BIT {
                self.advance(media.as_ref());
                mixed.clear();
                mixed.resize(BIT * CHANNELS, 0.0);
                self.mix(&mut mixed);
                output.write(&mixed);
            }
            if self.counting {
                let played = self.count.as_ref().map_or(0, |count| count.played);
                let position = played.saturating_sub(output.waiting()) as f64 / f64::from(RATE);
                self.heard.lock().unwrap_or_else(PoisonError::into_inner).position = position;
            }
            output.wait(wake);
        }
    }

    fn load_count(&mut self, media: Option<&Media>, count: Option<Source>) {
        let wanted = count.is_some();
        self.count = count.and_then(|source| self.open(media, &source, "Countdown sound"));
        let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = &self.count {
            heard.count_length = count.length;
        } else {
            if wanted {
                heard.marks.clear();
            }
            if self.parts.count && self.config.count_sound != CountSound::None {
                drop(heard);
                self.beep = self.open(media, &Source::Memory(tones::BEEP), "Beep");
            }
        }
    }

    /// Opens a sound, or says in the log why it can't be.
    fn open(&self, media: Option<&Media>, source: &Source, what: &str) -> Option<Track> {
        match Track::open(media?, source) {
            Ok(track) => Some(track),
            Err(error) => {
                self.home.log(format!("{what}: {error}"));
                None
            }
        }
    }

    fn obey(&mut self, command: Command) {
        match command {
            Command::Count => {
                if self.count.is_none() {
                    // It couldn't be played after all, so the screen goes by the clock.
                    self.heard.lock().unwrap_or_else(PoisonError::into_inner).count_started = false;
                    return;
                }
                self.counting = true;
                // The voice would talk over the numbers.
                self.voice = None;
                self.voice_again = None;
                self.play_alarm();
                self.step(UNDER_COUNT, 0.6);
            }
            Command::Beep => self.beeping = self.beep.as_mut().is_some_and(Track::rewind),
        }
    }

    fn step(&mut self, to: f32, seconds: f64) {
        self.level_to = to;
        self.level_step = (to - self.level).abs() / frames(seconds).max(1) as f32;
    }

    fn play_alarm(&mut self) {
        if let Some(alarm) = &mut self.alarm {
            alarm.playing = true;
        }
    }

    /// What's due now.
    fn advance(&mut self, media: Option<&Media>) {
        if !self.sounding && self.frame >= self.starts {
            self.sounding = true;
            self.sound(media);
        }
        if self.voice_again.is_some_and(|at| self.frame >= at) {
            self.voice_again = None;
            self.step(UNDER_VOICE, 0.4);
            if !self.voice.as_mut().is_some_and(Track::rewind) {
                self.voice = None;
                self.step(FULL, 0.3);
            }
        }
        if self.sounding && self.frame >= self.starts + frames(LONGEST_WAIT) {
            self.play_alarm();
        }
        if self.sounding && self.config.alarm_holds && self.config.alarm_volume > 0 && self.frame >= self.held + frames(0.7) {
            self.held = self.frame;
            self.volume.hold(self.config.alarm_volume as f32 / 100.0);
        }
    }

    fn sound(&mut self, media: Option<&Media>) {
        if self.config.alarm_volume > 0 {
            self.volume.raise(self.config.alarm_volume as f32 / 100.0);
        }
        self.held = self.frame;
        let said = if self.parts.voice && !self.counting { self.voice_file() } else { None };
        let voice = said.as_ref().and_then(|source| self.open(media, source, "Voice"));
        self.level = if voice.is_some() {
            UNDER_VOICE
        } else if self.counting {
            UNDER_COUNT
        } else {
            FULL
        };
        self.level_to = self.level;
        if self.parts.alarm {
            let playing = voice.is_none() || !self.config.alarm_waits;
            self.alarm = Some(Alarm { track: self.alarm_track(media), playing });
        }
        let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        heard.voice_length = voice.as_ref().and_then(|voice| voice.length);
        heard.ready = true;
        drop(heard);
        self.voice = voice;
    }

    /// The owner's own, or the one they picked, or one that needs nothing.
    fn alarm_track(&self, media: Option<&Media>) -> Track {
        let own = self.home.sound(self.config.alarm_clip.as_deref()).map(Source::File);
        let picked = tones::find(&self.config.alarm_tone).unwrap_or(&tones::TONES[0]);
        let built_in = [picked.sound, tones::find("fire").map_or(&[], |tone| tone.sound)];
        own.into_iter()
            .chain(built_in.into_iter().filter(|sound| !sound.is_empty()).map(Source::Memory))
            .find_map(|source| self.open(media, &source, "Alarm sound"))
            .unwrap_or_else(Track::plain)
    }

    fn voice_file(&self) -> Option<Source> {
        let file = match self.config.voice {
            AlarmVoice::None => None,
            AlarmVoice::Clip => self.home.sound(self.config.voice_clip.as_deref()),
            AlarmVoice::Spoken => speech::said(&self.home, &self.config),
        };
        file.map(Source::File)
    }

    /// The next bit of sound, on top of silence.
    fn mix(&mut self, out: &mut [f32]) {
        let bit = (out.len() / CHANNELS) as u64;
        let most = self.level_step * bit as f32;
        self.level += (self.level_to - self.level).clamp(-most, most);
        if let Some(alarm) = &mut self.alarm
            && alarm.playing
        {
            let since = (self.frame - self.starts) as f64 / f64::from(RATE);
            let rise = if self.config.alarm_rises { (QUIET + (1.0 - QUIET) * since / RISE).clamp(QUIET, 1.0) } else { 1.0 };
            let to = self.level * rise as f32 * self.config.alarm_level as f32 / 100.0;
            let from = if self.alarm_volume > 0.0 { self.alarm_volume } else { to };
            self.alarm_volume = to;
            if !alarm.track.mix(out, (from, to), true) {
                // Whatever broke it, something keeps sounding.
                self.home.log("Alarm sound: it stopped by itself.");
                alarm.track = Track::plain();
            }
        }
        if self.voice_again.is_none()
            && let Some(voice) = &mut self.voice
        {
            let volume = self.config.voice_level as f32 / 100.0;
            if !voice.mix(out, (volume, volume), false) {
                self.said();
            }
        }
        if self.counting
            && let Some(count) = &mut self.count
        {
            count.mix(out, (1.0, 1.0), false);
        }
        if self.beeping
            && let Some(beep) = &mut self.beep
        {
            self.beeping = beep.mix(out, (1.0, 1.0), false);
        }
        self.frame += bit;
    }

    /// The voice has finished.
    fn said(&mut self) {
        self.play_alarm();
        self.step(FULL, 1.5);
        if self.config.voice_every > 0 {
            self.voice_again = Some(self.frame + frames(f64::from(self.config.voice_every)));
        } else {
            self.voice = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use crate::sound::{Silent, tests::wave};
    use crate::volume::{NoSpeakers, tests::Pretend};
    use std::fs;
    use std::time::Instant;

    #[test]
    fn a_recorded_countdown_is_followed_second_by_second() {
        assert_eq!(even(3.5), [(3, 0.5), (2, 1.5), (1, 2.5), (0, 3.5)]);
        assert_eq!(even(10.0)[0], (10, 0.0));
        assert_eq!(even(25.0)[0], (25, 0.0)); // the longest there can be still fits the shortest countdown
    }

    #[test]
    fn a_file_of_marks_has_to_make_sense() {
        let home = Scratch::new();
        let file = home.folder().join("marks.json");
        for (json, fine) in [
            ("[[2, 0.1], [1, 1.1], [0, 2.1]]", true),
            ("[[0, 2.1], [2, 0.1], [1, 1.1]]", true), // in any order
            ("[[2, 0.1], [1, 1.1]]", false),
            ("[[1, 0.1], [2, 1.1], [0, 2.1]]", false),
            ("[[40, 0.1], [0, 2.1]]", false),
            ("[[5, 0.1], [0, 31]]", false),
            ("[[1, -5], [0, 2]]", false),
            ("{}", false),
            ("nonsense", false),
        ] {
            fs::write(&file, json).unwrap();
            assert_eq!(read_marks(&home, &file).is_some(), fine, "{json}");
        }
        assert!(read_marks(&home, &home.folder().join("missing.json")).is_none());
    }

    fn quiet() -> sound::Open {
        Arc::new(|| Box::new(Silent::new()))
    }

    fn start(home: &Home, config: &VigilConfig, parts: AlarmParts) -> Siren {
        Siren::start(home, config, parts, true, quiet(), Arc::new(NoSpeakers)).unwrap()
    }

    /// A performance without its thread, so time is only what's mixed.
    fn perform(home: &Home, config: &VigilConfig, parts: AlarmParts) -> (Performance, Media) {
        let media = Media::start().unwrap();
        let (count, marks) = if parts.count { recording(home, config) } else { (None, Marks::new()) };
        let heard = Arc::new(Mutex::new(Heard { marks, ..Default::default() }));
        let mut performance = Performance::new(home.clone(), config.clone(), parts, heard, Arc::new(NoSpeakers));
        performance.starts = frames(f64::from(config.alarm_delay));
        performance.load_count(Some(&media), count);
        (performance, media)
    }

    /// How loud these seconds are at most.
    fn listen(performance: &mut Performance, media: &Media, seconds: f64) -> f32 {
        let mut loudest = 0.0f32;
        for _ in 0..(seconds * 100.0).round() as usize {
            performance.advance(Some(media));
            let mut out = vec![0.0; BIT * CHANNELS];
            performance.mix(&mut out);
            loudest = out.iter().fold(loudest, |most, sample| most.max(sample.abs()));
        }
        loudest
    }

    /// An alarm that's always as loud, so what's done to it can be heard.
    fn with_sounds(home: &Home) -> VigilConfig {
        fs::create_dir_all(home.sounds()).unwrap();
        for (name, seconds, loud) in [("alarm.wav", 1.0, true), ("words.wav", 2.0, false), ("count.wav", 3.0, false)] {
            let file = home.sounds().join(name);
            if !file.exists() {
                fs::write(file, wave(seconds, loud)).unwrap(); // or it's being played
            }
        }
        VigilConfig {
            alarm_clip: Some("alarm.wav".into()),
            voice: AlarmVoice::Clip,
            voice_clip: Some("words.wav".into()),
            count_sound: CountSound::Clip,
            count_clip: Some("count.wav".into()),
            count_clip_zero: 3.0,
            ..Default::default()
        }
    }

    #[test]
    fn the_alarm_steps_back_for_the_voice_and_the_countdown() {
        let home = Scratch::new();
        let config = VigilConfig { voice_every: 4, ..with_sounds(&home) };
        let (mut show, media) = perform(&home, &config, AlarmParts::ALL);
        let loud = 12000.0 / 32768.0;
        let near = |heard: f32, level: f32| assert!((heard - loud * level).abs() < 0.03, "{heard} is not {level} of {loud}");
        near(listen(&mut show, &media, 1.9), UNDER_VOICE);
        listen(&mut show, &media, 2.0); // it swells
        near(listen(&mut show, &media, 1.0), FULL);
        listen(&mut show, &media, 2.0); // and says it again
        near(listen(&mut show, &media, 1.0), UNDER_VOICE);
        show.obey(Command::Count);
        listen(&mut show, &media, 0.7);
        near(listen(&mut show, &media, 1.0), UNDER_COUNT);
        assert!(show.voice.is_none());
    }

    #[test]
    fn it_waits_the_way_the_owner_wants() {
        let home = Scratch::new();
        let mut config = VigilConfig { alarm_delay: 2, alarm_waits: true, ..with_sounds(&home) };
        let (mut show, media) = perform(&home, &config, AlarmParts::ALL);
        assert_eq!(listen(&mut show, &media, 3.9), 0.0); // two seconds of nothing, and two of a (silent) voice
        assert!(listen(&mut show, &media, 1.0) > 0.1);
        // Rising, it starts quiet.
        config = VigilConfig { alarm_rises: true, voice: AlarmVoice::None, ..with_sounds(&home) };
        let (mut show, media) = perform(&home, &config, AlarmParts::ALARM);
        let early = listen(&mut show, &media, 0.5);
        listen(&mut show, &media, 9.6);
        let late = listen(&mut show, &media, 0.5);
        assert!(early > 0.01 && early < late * 0.25, "{early} {late}");
    }

    #[test]
    fn broken_files_never_silence_it() {
        let home = Scratch::new();
        let config = with_sounds(&home);
        for name in ["alarm.wav", "words.wav", "count.wav"] {
            fs::write(home.sounds().join(name), "nonsense, not a sound").unwrap();
        }
        let (mut show, media) = perform(&home, &config, AlarmParts::ALL);
        assert!(listen(&mut show, &media, 1.0) > 0.1);
        let log = home.log_text();
        for what in ["Alarm sound: ", "Voice: ", "Countdown sound: "] {
            assert!(log.contains(what), "{log}");
        }
        assert!(show.heard.lock().unwrap().marks.is_empty() && show.beep.is_some());
        // Without Media Foundation there's still a noise.
        let (mut show, _) = perform(&home, &config, AlarmParts::ALARM);
        show.alarm = None;
        show.sounding = true;
        show.sound(None);
        let mut out = vec![0.0; BIT * CHANNELS * 10];
        show.mix(&mut out);
        assert!(out.iter().any(|sample| sample.abs() > 0.3));
    }

    #[test]
    fn beeps_when_no_recording_counts() {
        let home = Scratch::new();
        let config = VigilConfig { count_sound: CountSound::Beeps, ..Default::default() };
        let (mut show, media) = perform(&home, &config, AlarmParts::COUNT);
        assert_eq!(listen(&mut show, &media, 0.5), 0.0);
        show.obey(Command::Beep);
        assert!(listen(&mut show, &media, 0.5) > 0.1);
        let config = VigilConfig { count_sound: CountSound::None, ..Default::default() };
        let (mut show, media) = perform(&home, &config, AlarmParts::COUNT);
        show.obey(Command::Beep);
        assert_eq!(listen(&mut show, &media, 0.5), 0.0);
    }

    #[test]
    fn the_screen_can_follow_the_recording() {
        let home = Scratch::new();
        let config = VigilConfig { count_clip_zero: 0.6, ..with_sounds(&home) };
        fs::write(home.sounds().join("count.json"), "[[5, 0.0], [4, 0.2], [0, 0.6]]").unwrap();
        let siren = start(&home, &config, AlarmParts::ALL);
        assert_eq!(siren.zero_at(), 0.6);
        assert_eq!(siren.number(), None);
        let (voice, count) = siren.lengths(Duration::from_secs(20));
        assert!((voice.unwrap() - 2.0).abs() < 0.1 && (count.unwrap() - 3.0).abs() < 0.1);
        let begun = Instant::now();
        siren.start_count();
        assert!(siren.count_started());
        let mut seen = Vec::new();
        while seen.last() != Some(&0) {
            assert!(begun.elapsed() < Duration::from_secs(10), "{seen:?}");
            if let Some((number, _)) = siren.number()
                && seen.last() != Some(&number)
            {
                seen.push(number);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(begun.elapsed() >= Duration::from_millis(550));
        assert_eq!(*seen.last().unwrap(), 0);
        drop(siren);
        assert!(
            home.log_text().contains("Siren started (alarm.wav; voice Clip; countdown Clip).")
                && home.log_text().contains("Siren stopped.")
        );
    }

    #[test]
    fn the_speakers_go_up_and_back() {
        let home = Scratch::new();
        let speakers = Pretend::new();
        let config = VigilConfig { alarm_volume: 80, voice: AlarmVoice::None, count_sound: CountSound::None, ..Default::default() };
        let siren = Siren::start(&home, &config, AlarmParts::ALARM, true, quiet(), speakers.clone()).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let wait_for = |level: (f32, bool)| {
            while speakers.levels()[0] != level {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for((0.8, false));
        speakers.change(0.0, true); // someone wants quiet
        wait_for((0.8, false));
        drop(siren);
        assert_eq!(speakers.levels()[0], (0.35, true));

        let silent = VigilConfig { alarm_sound: false, ..Default::default() };
        assert!(Siren::start(&home, &silent, AlarmParts::ALL, true, quiet(), speakers).is_none());
    }
}

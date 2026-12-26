//! The Alarm tab: what goes off after too many wrong tries.

use std::sync::Arc;

use egui::Ui;
use soltex_ui::{Button, Palette, Row, Slider, checkbox, confirm, expander, hint, link, section, segmented, select};
use soltex_vigil::config::{
    AlarmScreens, AlarmVoice, CountSound, ExpiryAction, MAX_ALARM_DELAY, MAX_HEADLINE, MAX_MESSAGE, MAX_VOICE_TEXT, MonitorMode,
    SettingsGroup,
};
use soltex_vigil::theme::{ALARM_COLORS, Palette as LockPalette, Rgb};
use soltex_vigil::tones::{PRESETS, TONES};
use soltex_vigil::{AlarmParts, PreviewState, USUAL_WORDS, VigilConfig, Voice};

use super::desk::{Desk, FileFor, Found, Preview};
use super::rows::Range;
use super::screens::prompt_screen;
use super::{Tab, entry};
use crate::app::App;
use crate::search::Entry;
use crate::vigil::{Facts, Screen};

const SOUND: &str = "Alarm sound";
const WHICH: &str = "Alarm";
const VOLUME: &str = "Volume";
const HOLDS: &str = "Turn it back up";
const RISES: &str = "Get louder";
const DELAY: &str = "Silence first";
const COLOR: &str = "Alarm color";
const HEADLINE: &str = "Headline";
const MESSAGE: &str = "Message";
const WHERE: &str = "Where it shows";
const LOOK: &str = "More about how it looks";
const SOUNDS: &str = "Pick each sound yourself";

const FLASH: &str = "Flash";
const SECOND_COLOR: &str = "Second color";
const FAST: &str = "How often";
const BACKGROUND: &str = "Background";
const BIG: &str = "Big headline";
const NUMBER: &str = "Show the countdown";
const TELLS: &str = "Say what Vigil is doing";
const EVERYWHERE: &str = "Words on every monitor";

const TONE: &str = "Sound";
const TONE_LEVEL: &str = "Sound loudness";
const VOICE: &str = "Voice";
const VOICE_FILE: &str = "Voice recording";
const VOICE_WORDS: &str = "What it says";
const VOICE_LEVEL: &str = "Voice loudness";
const VOICE_FIRST: &str = "Voice first";
const VOICE_AGAIN: &str = "Say it again";
const COUNTING: &str = "Counting down";
const COUNT_FILE: &str = "Countdown recording";
const COUNT_ZERO: &str = "Zero is heard after";
const SPEAKER: &str = "Windows' voice";
const SPEED: &str = "How fast it speaks";

pub fn entries() -> Vec<Entry> {
    let tab = Tab::Alarm;
    let look = |title, words| entry(tab, title, words).at(LOOK);
    let sound = |title, words| entry(tab, title, words).at(SOUNDS);
    vec![
        entry(tab, SOUND, "siren silent mute"),
        entry(tab, WHICH, "siren klaxon buzzer fire chime preset"),
        entry(tab, VOLUME, "alarm loud quiet"),
        entry(tab, HOLDS, "alarm volume muted"),
        entry(tab, RISES, "alarm quiet start fade"),
        entry(tab, DELAY, "alarm wait seconds"),
        entry(tab, COLOR, "red screen flash"),
        entry(tab, HEADLINE, "alarm words access denied"),
        entry(tab, MESSAGE, "alarm words text"),
        entry(tab, WHERE, "alarm monitors screens"),
        look("Flashing", "alarm flash second color twice"),
        look("Alarm background picture", "video image"),
        sound("Alarm voice", "speak say recording words warning"),
        sound("Countdown sound", "beeps count spoken"),
    ]
}

#[derive(Default)]
pub struct AlarmTab {
    preview: Preview,
    voices: Found<Vec<Voice>>,
    look_open: bool,
    sounds_open: bool,
    resets: bool,
}

fn percent(value: f32) -> String {
    format!("{value:.0}%")
}

/// Something that shows against the first colour.
fn second_color(config: &VigilConfig) -> &'static str {
    let blue = "#1D4F9E";
    if config.alarm_color.as_deref().is_some_and(|color| color.eq_ignore_ascii_case(blue)) { "#FFFFFF" } else { blue }
}

fn rgb(text: &str) -> Rgb {
    Rgb::parse(text).unwrap_or(Rgb::WHITE)
}

impl AlarmTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts, trying: bool) -> bool {
        let mut tries = false;
        ui.add_space(8.0);
        let width = 480.0_f32.min(ui.available_width());
        self.preview.show(ui, app, desk, PreviewState::AlarmThumbnail(None), width);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let ready = !app.separate && !trying;
            let button =
                Button::new("Try it for real").enabled(ready).tip("Shows the alarm and plays it, for 12 seconds. Nothing else happens.");
            tries = button.show(ui).clicked();
            hint(ui, "As loud as it will be, for 12 seconds. Esc ends it.");
        });
        self.basics(ui, app, desk);
        self.screen(ui, app, desk, facts);
        self.sounds(ui, app, desk);
        ui.add_space(12.0);
        if link(ui, "Put the alarm back to how it came").clicked() {
            self.resets = true;
        }
        if self.resets
            && let Some(yes) =
                confirm(ui.ctx(), "Put the alarm back?", "Its sounds, words and colors go back to how they came.", "Put back", false)
        {
            self.resets = false;
            if yes {
                desk.set("reset", |config| {
                    let usual = VigilConfig::default();
                    config.reset(SettingsGroup::CustomAlarm);
                    (config.alarm_sound, config.alarm_volume, config.alarm_holds) =
                        (usual.alarm_sound, usual.alarm_volume, usual.alarm_holds);
                    (config.alarm_rises, config.alarm_delay) = (usual.alarm_rises, usual.alarm_delay);
                });
                desk.save(app);
            }
        }
        tries
    }

    fn basics(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        section(ui, "Sound", "");
        let row = Row::new(SOUND).hint("Without it, the screens still show the alarm.");
        desk.switch(ui, row, SOUND, |c| c.alarm_sound, |c, on| c.alarm_sound = on);
        if !desk.config.alarm_sound {
            return;
        }
        // The last one is the owner's own mix.
        let now = desk.preset().and_then(|now| PRESETS.iter().position(|preset| preset.id == now.id)).unwrap_or(PRESETS.len());
        let mut chosen = now;
        let mut choices: Vec<(usize, String)> = PRESETS.iter().enumerate().map(|(index, preset)| (index, preset.name.to_owned())).collect();
        if now == PRESETS.len() {
            choices.push((now, "Your own".to_owned()));
        }
        let about = PRESETS.get(now).map_or("The sounds you picked below.", |preset| preset.about);
        Row::new(WHICH).hint(about).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            select(ui, WHICH, &mut chosen, &choices, 180.0);
            desk.play_button(ui, app, "the alarm", AlarmParts::ALL, VigilConfig::clone);
        });
        if chosen != now
            && let Some(preset) = PRESETS.get(chosen)
        {
            desk.set(WHICH, move |config| preset.apply(config));
        }
        let volume = desk.config.alarm_volume;
        let (about, loud) = match volume {
            0 => ("Your speakers stay as they are.", false),
            1..=25 => ("Quiet.", false),
            26..=59 => ("You'd hear it in the next room.", false),
            60..=99 => ("Loud.", true),
            _ => ("As loud as it goes.", true),
        };
        let p = Palette::of(ui);
        let row = Row::new(VOLUME).hint(about).status(p.warn, if loud { "Never with headphones on. This loud, it can hurt." } else { "" });
        let range = Range { range: 0.0..=100.0, step: 5.0, reading: percent };
        desk.slide(ui, row, VOLUME, range, |c| c.alarm_volume, |c, value| c.alarm_volume = value);
        if volume > 0 {
            let row = Row::new(HOLDS).hint("If someone turns the speakers down or mutes them.");
            desk.switch(ui, row, HOLDS, |c| c.alarm_holds, |c, on| c.alarm_holds = on);
        }
        let row = Row::new(RISES).hint("Starts quiet, and is at its loudest ten seconds later.");
        desk.switch(ui, row, RISES, |c| c.alarm_rises, |c, on| c.alarm_rises = on);
        let reading = |value: f32| if value < 1.0 { "Off".to_owned() } else { format!("{value:.0} s") };
        let range = Range { range: 0.0..=MAX_ALARM_DELAY as f32, step: 1.0, reading };
        let about = format!("Time to get your {} right before it sounds.", desk.secret_word());
        desk.slide(ui, Row::new(DELAY).hint(&about).last(), DELAY, range, |c| c.alarm_delay, |c, value| c.alarm_delay = value);
    }

    fn screen(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) {
        section(ui, "On screen", "");
        let hard = LockPalette::needs_panel(
            &VigilConfig { alarm_color: desk.config.alarm_color.clone(), alarm_flash: false, ..VigilConfig::default() },
            false,
        );
        let about = if hard { "White is hard to read on this one, so the words get a dark panel." } else { "" };
        desk.tint(ui, Row::new(COLOR).hint(about), COLOR, &ALARM_COLORS, |c| c.alarm_color.clone(), |c, color| c.alarm_color = color);
        Row::new(HEADLINE).show(ui, |ui| {
            let now = desk.config.alarm_headline.clone();
            desk.text(ui, HEADLINE, "ACCESS DENIED", (260.0, MAX_HEADLINE), now, |c, text| c.alarm_headline = text);
        });
        let word = desk.secret_word();
        let usual = match desk.config.expiry {
            ExpiryAction::ShutDown => "at 0: this PC shuts down".to_owned(),
            ExpiryAction::SignOut => "at 0: Windows signs out".to_owned(),
            ExpiryAction::LockWindows => "at 0: Windows locks".to_owned(),
            ExpiryAction::KeepAlarm => format!("stops with the right {word}"),
        };
        let row = Row::new(MESSAGE).hint("The line under it.");
        let row = if facts.screens.len() > 1 { row } else { row.last() };
        row.show(ui, |ui| {
            let now = desk.config.alarm_message.clone();
            desk.text(ui, MESSAGE, &usual, (260.0, MAX_MESSAGE), now, |c, text| c.alarm_message = text);
        });
        if facts.screens.len() > 1 {
            self.places(ui, desk, facts);
        }
        ui.add_space(14.0);
        self.look_open |= soltex_ui::revealed(ui.ctx(), LOOK);
        let mut open = self.look_open;
        expander(
            ui,
            LOOK,
            "Flashing, a picture behind it, and what the words say.",
            &mut open,
            |_| {},
            |ui| self.look(ui, app, desk, facts),
        );
        self.look_open = open;
    }

    fn places(&mut self, ui: &mut Ui, desk: &mut Desk, facts: &Facts) {
        let about = match desk.config.alarm_screens {
            AlarmScreens::All => "",
            AlarmScreens::Main => "The one you unlock on. The others stay black.",
            AlarmScreens::Chosen => "And always the one you unlock on.",
        };
        let choices =
            [(AlarmScreens::All, "Every monitor"), (AlarmScreens::Main, "Only the main one"), (AlarmScreens::Chosen, "Chosen monitors")];
        let chosen = desk.config.alarm_screens == AlarmScreens::Chosen;
        let row = Row::new(WHERE).hint(about);
        let row = if chosen { row } else { row.last() };
        desk.choose(ui, row, (WHERE, 180.0), &choices, |c| c.alarm_screens, |c, choice| c.alarm_screens = choice);
        if !chosen {
            return;
        }
        let prompt = prompt_screen(&desk.config, &facts.screens).map(|screen| screen.id.clone());
        for (index, screen) in facts.screens.iter().enumerate().filter(|(_, screen)| Some(&screen.id) != prompt.as_ref()) {
            let Screen { id, name, .. } = screen;
            let visible = desk.config.monitor_mode(id) == MonitorMode::Leave;
            let mut on = !visible && desk.config.alarm_monitors.iter().any(|other| other.eq_ignore_ascii_case(id));
            let text = format!("{}  {name}{}", index + 1, if visible { ", left visible" } else { "" });
            let clicked = ui.add_enabled_ui(!visible, |ui| checkbox(ui, &mut on, &text).changed()).inner;
            if clicked {
                let mut monitors = desk.config.alarm_monitors.clone();
                monitors.retain(|other| !other.eq_ignore_ascii_case(id));
                if on {
                    monitors.push(id.clone());
                }
                desk.set("alarm monitors", move |config| config.alarm_monitors.clone_from(&monitors));
            }
            ui.add_space(6.0);
        }
    }

    fn look(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) {
        #[derive(Clone, Copy, PartialEq)]
        enum Flash {
            Off,
            Shade,
            Second,
        }
        let mut flash = match (desk.config.alarm_flash, &desk.config.flash_color) {
            (false, _) => Flash::Off,
            (true, None) => Flash::Shade,
            (true, Some(_)) => Flash::Second,
        };
        let choices = [(Flash::Off, "Off"), (Flash::Shade, "A lighter shade"), (Flash::Second, "Two colors")];
        if Row::new(FLASH).show(ui, |ui| segmented(ui, FLASH, &mut flash, &choices).changed()) {
            desk.set(FLASH, move |config| {
                config.alarm_flash = flash != Flash::Off;
                match flash {
                    Flash::Off => {}
                    Flash::Shade => config.flash_color = None,
                    Flash::Second => {
                        let color = config.flash_color.clone().unwrap_or_else(|| second_color(config).to_owned());
                        config.flash_color = Some(color);
                    }
                }
            });
        }
        if flash == Flash::Second {
            let usual = second_color(&desk.config);
            let mut colors = vec![("Blue", rgb("#1D4F9E")), ("White", Rgb::WHITE), ("Black", Rgb::BLACK), ("Yellow", rgb("#DCC36A"))];
            colors.sort_by_key(|(_, color)| *color != rgb(usual));
            let put = |c: &mut VigilConfig, color: Option<String>| {
                c.flash_color = Some(color.unwrap_or_else(|| second_color(c).to_owned()));
            };
            desk.tint(ui, Row::new(SECOND_COLOR).child(), SECOND_COLOR, &colors, |c| c.flash_color.clone(), put);
        }
        if flash != Flash::Off {
            let row = Row::new(FAST).hint("Never faster: that can set off seizures.").child();
            desk.choose(
                ui,
                row,
                (FAST, 160.0),
                &[(1, "Once a second"), (2, "Twice a second")],
                |c| c.flashes_per_second,
                |c, times| {
                    c.flashes_per_second = times;
                },
            );
        }
        desk.file(ui, app, BACKGROUND, "A picture or video instead of the color.", FileFor::AlarmPicture, false);
        let row = Row::new(BIG).hint("Large, above the countdown.");
        desk.switch(ui, row, BIG, |c| c.alarm_big_headline, |c, on| c.alarm_big_headline = on);
        desk.switch(ui, Row::new(NUMBER), NUMBER, |c| c.alarm_number, |c, on| c.alarm_number = on);
        let several = facts.screens.len() > 1 && desk.config.alarm_screens != AlarmScreens::Main;
        let row = Row::new(TELLS).hint("That you've been alerted and the camera is recording, when that's so.");
        let row = if several { row } else { row.last() };
        desk.switch(ui, row, TELLS, |c| c.alarm_tells, |c, on| c.alarm_tells = on);
        if several {
            let row = Row::new(EVERYWHERE).last();
            desk.switch(ui, row, EVERYWHERE, |c| c.alarm_words_everywhere, |c, on| c.alarm_words_everywhere = on);
        }
    }

    fn sounds(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        if !desk.config.alarm_sound {
            return;
        }
        ui.add_space(4.0);
        self.sounds_open |= soltex_ui::revealed(ui.ctx(), SOUNDS);
        let mut open = self.sounds_open;
        expander(
            ui,
            SOUNDS,
            "The alarm, what's said over it, and the last ten seconds.",
            &mut open,
            |_| {},
            |ui| {
                self.tone(ui, app, desk);
                self.voice(ui, app, desk);
                self.count(ui, app, desk);
            },
        );
        self.sounds_open = open;
    }

    fn tone(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        // One past the last is a file of the owner's.
        let now = match &desk.config.alarm_clip {
            Some(_) => TONES.len(),
            None => TONES.iter().position(|tone| tone.id == desk.config.alarm_tone).unwrap_or(0),
        };
        let mut chosen = now;
        let mut choices: Vec<(usize, String)> = TONES.iter().enumerate().map(|(index, tone)| (index, tone.name.to_owned())).collect();
        choices.push((TONES.len(), "A file of your own\u{2026}".to_owned()));
        Row::new(TONE).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            select(ui, TONE, &mut chosen, &choices, 180.0);
            desk.play_button(ui, app, "the sound", AlarmParts::ALARM, VigilConfig::clone);
        });
        if chosen != now {
            match TONES.get(chosen) {
                Some(tone) => desk.set(TONE, |config| {
                    config.alarm_clip = None;
                    config.alarm_tone = tone.id.to_owned();
                }),
                None => desk.pick(app, FileFor::Alarm),
            }
        }
        if desk.config.alarm_clip.is_some() || desk.file_problem.as_ref().is_some_and(|(what, _)| *what == FileFor::Alarm) {
            desk.file(ui, app, "Your alarm sound", "", FileFor::Alarm, true);
        }
        let range = || Range { range: 10.0..=100.0, step: 5.0, reading: percent };
        let row = Row::new(TONE_LEVEL).hint("Next to the voice.");
        desk.slide(ui, row, TONE_LEVEL, range(), |c| c.alarm_level, |c, value| c.alarm_level = value);
    }

    fn voice(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        let mut voice = desk.config.voice;
        let choices: Vec<(AlarmVoice, String)> = AlarmVoice::ALL
            .iter()
            .map(|voice| {
                let words = match voice {
                    AlarmVoice::None => "Says nothing",
                    AlarmVoice::Clip => "A recording",
                    AlarmVoice::Spoken => "Windows says it",
                    #[allow(unreachable_patterns)]
                    _ => "Original",
                };
                (*voice, words.to_owned())
            })
            .collect();
        let changed = Row::new(VOICE).hint("Heard over the alarm.").show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let changed = select(ui, VOICE, &mut voice, &choices, 180.0).changed();
            if desk.config.voice != AlarmVoice::None {
                desk.play_button(ui, app, "the voice", AlarmParts::VOICE, VigilConfig::clone);
            }
            changed
        });
        if changed {
            desk.set(VOICE, move |config| config.voice = voice);
        }
        if voice == AlarmVoice::Clip {
            desk.file(ui, app, VOICE_FILE, "None chosen yet, so nothing is said.", FileFor::Voice, true);
        }
        if voice == AlarmVoice::Spoken {
            Row::new(VOICE_WORDS).child().show(ui, |ui| {
                let now = desk.config.voice_text.clone();
                desk.text(ui, VOICE_WORDS, USUAL_WORDS, (320.0, MAX_VOICE_TEXT), now, |c, text| c.voice_text = text);
            });
            let words = |value: f32| match value.round() as i32 {
                0 => "Normal".to_owned(),
                slower if slower < 0 => format!("{} slower", -slower),
                faster => format!("{faster} faster"),
            };
            let range = Range { range: -5.0..=5.0, step: 1.0, reading: words };
            desk.slide(ui, Row::new(SPEED).child(), SPEED, range, |c| c.voice_rate, |c, value| c.voice_rate = value);
        }
        if voice == AlarmVoice::Spoken || desk.config.count_sound == CountSound::Spoken {
            self.speaker(ui, app, desk);
        }
        if voice == AlarmVoice::None {
            return;
        }
        let range = Range { range: 10.0..=100.0, step: 5.0, reading: percent };
        desk.slide(ui, Row::new(VOICE_LEVEL).child(), VOICE_LEVEL, range, |c| c.voice_level, |c, value| c.voice_level = value);
        let row = Row::new(VOICE_FIRST).hint("The alarm starts once it has finished.").child();
        desk.switch(ui, row, VOICE_FIRST, |c| c.alarm_waits, |c, on| c.alarm_waits = on);
        let mut choices = vec![(0, "Only once"), (5, "After 5 seconds"), (15, "After 15 seconds"), (30, "After 30 seconds")];
        let now = desk.config.voice_every;
        let own = format!("After {now} seconds");
        if choices.iter().all(|(seconds, _)| *seconds != now) {
            choices.push((now, &own));
        }
        desk.choose(ui, Row::new(VOICE_AGAIN).child(), (VOICE_AGAIN, 180.0), &choices, |c| c.voice_every, |c, every| c.voice_every = every);
    }

    fn speaker(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        let home = desk.home.clone();
        let made_up = app.made_up_voices();
        let voices = self.voices.get(app, move || made_up.unwrap_or_else(|| soltex_vigil::voices(&home)));
        let mut choices = vec![(None, "The usual one".to_owned())];
        choices.extend(voices.into_iter().flatten().map(|voice| (Some(voice.id.clone()), voice.name.clone())));
        let mut chosen = desk.config.voice_name.clone();
        if choices.iter().all(|(id, _)| *id != chosen) {
            choices.push((chosen.clone(), if voices.is_some() { "One that's gone" } else { "Looking for voices\u{2026}" }.to_owned()));
        }
        if Row::new(SPEAKER).child().show(ui, |ui| select(ui, SPEAKER, &mut chosen, &choices, 260.0).changed()) {
            desk.set(SPEAKER, move |config| config.voice_name.clone_from(&chosen));
        }
    }

    fn count(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        let mut count = desk.config.count_sound;
        let choices: Vec<(CountSound, String)> = CountSound::ALL
            .iter()
            .map(|count| {
                let words = match count {
                    CountSound::Beeps => "Beeps",
                    CountSound::Spoken => "Windows counts",
                    CountSound::Clip => "A recording",
                    CountSound::None => "Nothing",
                    #[allow(unreachable_patterns)]
                    _ => "Original",
                };
                (*count, words.to_owned())
            })
            .collect();
        let clip = count == CountSound::Clip;
        let row = Row::new(COUNTING).hint("The last seconds of the countdown.");
        let changed = if clip { row } else { row.last() }.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let changed = select(ui, COUNTING, &mut count, &choices, 180.0).changed();
            if desk.config.count_sound != CountSound::None {
                desk.play_button(ui, app, "the countdown", AlarmParts::COUNT, VigilConfig::clone);
            }
            changed
        });
        if changed {
            desk.set(COUNTING, move |config| config.count_sound = count);
        }
        if clip {
            desk.file(ui, app, COUNT_FILE, "None chosen yet, so it beeps.", FileFor::Count, true);
            let mut zero = desk.config.count_clip_zero as f32;
            let slider = Slider::new(COUNT_ZERO, 1.0..=25.0).step(0.1).default(10.0).reading(|value| format!("{value:.1} s"));
            let row = Row::new(COUNT_ZERO).hint("How far into the recording it says zero.").child().last();
            if row.show(ui, |ui| slider.show(ui, &mut zero).changed()) {
                desk.set(COUNT_ZERO, move |config| config.count_clip_zero = f64::from((zero * 10.0).round() / 10.0));
            }
        }
    }
}

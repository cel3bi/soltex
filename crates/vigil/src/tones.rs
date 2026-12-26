//! The alarm sounds that come with Vigil, and whole alarms made from them.

use crate::config::{AlarmVoice, CountSound, VigilConfig};

/// An alarm sound that comes with Vigil.
#[derive(Debug)]
pub struct Tone {
    pub id: &'static str,
    pub name: &'static str,
    /// The sound itself, an MP3 that loops without a seam. Empty: a file of the owner's own, which this copy doesn't contain.
    pub(crate) sound: &'static [u8],
}

macro_rules! tone {
    ($id:literal, $name:literal) => {
        Tone { id: $id, name: $name, sound: include_bytes!(concat!("../assets/sounds/", $id, ".mp3")) }
    };
}

/// The first is the usual one.
pub static TONES: &[Tone] = &[
    tone!("fire", "Fire alarm"),
    tone!("siren", "Siren"),
    tone!("yelp", "Fast siren"),
    tone!("klaxon", "Klaxon"),
    tone!("buzzer", "Buzzer"),
    tone!("bell", "Bell"),
    tone!("two-tone", "Two-tone"),
    tone!("chime", "Soft chime"),
];

/// One short beep, with silence after it.
pub(crate) static BEEP: &[u8] = include_bytes!("../assets/sounds/beep.mp3");

pub(crate) const DEFAULT: &str = "fire";
pub(crate) const DEFAULT_VOICE: AlarmVoice = AlarmVoice::Spoken;
pub(crate) const DEFAULT_COUNT: CountSound = CountSound::Spoken;

pub fn find(id: &str) -> Option<&'static Tone> {
    TONES.iter().find(|tone| tone.id.eq_ignore_ascii_case(id))
}

/// A whole alarm to start from: what sounds, what it says, and how it counts.
#[derive(Debug, PartialEq)]
pub struct AlarmPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    tone: &'static str,
    voice: AlarmVoice,
    count: CountSound,
}

const fn preset(id: &'static str, name: &'static str, about: &'static str, voice: AlarmVoice, count: CountSound) -> AlarmPreset {
    AlarmPreset { id, name, about, tone: id, voice, count }
}

/// The first is the usual one.
pub static PRESETS: &[AlarmPreset] = &[
    preset("fire", "Fire alarm", "A fire alarm, a warning, and the countdown out loud.", AlarmVoice::Spoken, CountSound::Spoken),
    preset("siren", "Siren", "A siren, a warning, and the countdown out loud.", AlarmVoice::Spoken, CountSound::Spoken),
    preset("klaxon", "Klaxon", "A klaxon, then beeps. Says nothing.", AlarmVoice::None, CountSound::Beeps),
    preset("buzzer", "Buzzer", "A harsh buzzer, then beeps. Says nothing.", AlarmVoice::None, CountSound::Beeps),
    preset("two-tone", "Two-tone", "Two tones, then beeps. Says nothing.", AlarmVoice::None, CountSound::Beeps),
    preset("chime", "Soft chime", "Gentle. For where a loud alarm would be too much.", AlarmVoice::None, CountSound::None),
];

impl AlarmPreset {
    /// Makes the alarm sound like this one. What's shown, how loud, and any files stay as they are.
    pub fn apply(&self, config: &mut VigilConfig) {
        config.alarm_sound = true;
        config.alarm_tone = self.tone.to_owned();
        config.alarm_clip = None;
        config.voice = self.voice;
        config.count_sound = self.count;
        if self.voice == AlarmVoice::Spoken {
            config.voice_text = None; // the usual warning
        }
    }

    /// The one these settings sound like, or `None` for something of the owner's own.
    pub fn current(config: &VigilConfig) -> Option<&'static Self> {
        if !config.alarm_sound || config.alarm_clip.is_some() || config.voice == AlarmVoice::Spoken && config.voice_text.is_some() {
            return None;
        }
        PRESETS.iter().find(|preset| {
            preset.tone.eq_ignore_ascii_case(&config.alarm_tone) && preset.voice == config.voice && preset.count == config.count_sound
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preset_changes_what_is_heard_and_nothing_else() {
        for preset in PRESETS {
            let mut config = VigilConfig {
                alarm_sound: false,
                alarm_clip: Some("mine.mp3".into()),
                alarm_headline: Some("Hi".into()),
                alarm_volume: 40,
                ..Default::default()
            };
            preset.apply(&mut config);
            assert_eq!(AlarmPreset::current(&config), Some(preset));
            assert_eq!((config.alarm_headline.as_deref(), config.alarm_volume), (Some("Hi"), 40));
            assert!(find(preset.tone).is_some());
            config.alarm_clip = Some("mine.mp3".into());
            assert_eq!(AlarmPreset::current(&config), None);
        }
        assert_eq!(AlarmPreset::current(&VigilConfig::default()), Some(&PRESETS[0]));
        let own_words = VigilConfig { voice: AlarmVoice::Spoken, voice_text: Some("Go away".into()), ..Default::default() };
        assert_eq!(AlarmPreset::current(&own_words), None);
    }

    #[test]
    fn every_public_sound_is_an_mp3() {
        for tone in TONES.iter().filter(|tone| tone.id != "original") {
            assert!(tone.sound.starts_with(b"ID3") || tone.sound[0] == 0xFF, "{}", tone.id);
        }
        assert!(BEEP.len() > 1000);
    }
}

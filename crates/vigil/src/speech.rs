//! Windows' own voices, for an alarm that says something. Everything is spoken into a file ahead of time, so the alarm has nothing
//! to wait for.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::Media::Speech::{
    IEnumSpObjectTokens, ISpObjectToken, ISpObjectTokenCategory, ISpStream, ISpVoice, SPCAT_VOICES, SPF_IS_NOT_XML, SPFM_CREATE_ALWAYS,
    SpObjectTokenCategory, SpStream, SpVoice,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR, Result, w};

use crate::config::{AlarmVoice, CountSound, VigilConfig};
use crate::crypto;
use crate::home::Home;

/// One of Windows' voices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Voice {
    /// What the settings remember.
    pub id: String,
    pub name: String,
}

const NEWER_VOICES: PCWSTR = w!(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Speech_OneCore\Voices");
const WAVE_FORMAT: GUID = GUID::from_u128(0xC31ADBAE_527F_4FF5_A230_F62BB61FF70C);
/// Samples a second, 16 bits, one channel.
const RATE: u32 = 22_050;
pub(crate) const COUNT_FROM: i32 = 10;

/// What it says until the owner has something better.
pub const USUAL_WORDS: &str = "Warning. This computer is protected. You have been recorded, and the owner has been alerted. Step away now.";

/// The voices on this PC, by name. Empty if Windows has none. Slow: call from a worker thread.
pub fn voices(home: &Home) -> Vec<Voice> {
    apart(home, || {
        let mut found: Vec<Voice> = Vec::new();
        for token in tokens(home) {
            let (Ok(id), Ok(name)) = (unsafe { token.GetId() }.map(taken), unsafe { token.GetStringValue(PCWSTR::null()) }.map(taken))
            else {
                continue;
            };
            let name = plain_name(&name);
            if !name.is_empty() && found.iter().all(|voice| voice.name != name) {
                found.push(Voice { id, name });
            }
        }
        Ok(found)
    })
    .unwrap_or_default()
}

/// "Microsoft Zira Desktop - English (United States)" is "Zira (English, United States)".
fn plain_name(name: &str) -> String {
    let name = name.replace("Microsoft ", "").replace(" Desktop", "");
    match name.split_once(" - ") {
        Some((who, language)) => format!("{who} ({})", language.replace(" (", ", ").trim_end_matches(')')),
        None => name,
    }
}

/// Makes the recordings these settings will need, so they're there when the alarm is. Slow: call from a worker thread, after the
/// settings change and before locking.
pub fn prepare_speech(home: &Home, config: &VigilConfig) {
    if !config.alarm_sound {
        return;
    }
    if config.voice == AlarmVoice::Spoken && said(home, config).is_none() {
        apart(home, || {
            let made = Draft::new(said_file(home, config));
            say(home, words(config), config.voice_name.as_deref(), config.voice_rate, &made.path)?;
            made.keep()
        });
    }
    if config.count_sound == CountSound::Spoken && counted(home, config).is_none() {
        apart(home, || {
            let made = Draft::new(counted_file(home, config));
            let samples = count(home, config.voice_name.as_deref(), &made.path)?;
            fs::write(&made.path, wave_file(&samples, RATE))?;
            made.keep()
        });
    }
}

/// "Ten" down to "one", one a second, with zero at the end. Each is said into `scratch` first.
fn count(home: &Home, voice: Option<&str>, scratch: &Path) -> Result<Vec<u8>> {
    let second = RATE as usize * 2;
    let mut sound = vec![0; (COUNT_FROM as usize + 1) * second];
    for (number, there) in (1..=COUNT_FROM).rev().zip(sound.chunks_exact_mut(second)) {
        say(home, &number.to_string(), voice, 2, scratch)?;
        let file = fs::read(scratch)?;
        let said = trim(samples(&file));
        // Each on its own second, cut short rather than run into the next.
        let length = said.len().min((second * 95 / 100) & !1);
        there[..length].copy_from_slice(&said[..length]);
    }
    Ok(sound)
}

fn words(config: &VigilConfig) -> &str {
    config.voice_text.as_deref().unwrap_or(USUAL_WORDS)
}

fn said_file(home: &Home, config: &VigilConfig) -> PathBuf {
    recording(home, "say", words(config), config.voice_name.as_deref(), config.voice_rate)
}

fn counted_file(home: &Home, config: &VigilConfig) -> PathBuf {
    recording(home, "count", "", config.voice_name.as_deref(), 0)
}

fn recording(home: &Home, what: &str, text: &str, voice: Option<&str>, rate: i32) -> PathBuf {
    let hash = crypto::hex(&crypto::sha256(format!("{text}\n{}\n{rate}", voice.unwrap_or_default()).as_bytes()));
    home.sounds().join("spoken").join(format!("{what}-{}.wav", hash[..16].to_lowercase()))
}

/// The words [`prepare_speech`] recorded, or `None`.
pub(crate) fn said(home: &Home, config: &VigilConfig) -> Option<PathBuf> {
    Some(said_file(home, config)).filter(|file| file.is_file())
}

/// And the countdown.
pub(crate) fn counted(home: &Home, config: &VigilConfig) -> Option<PathBuf> {
    Some(counted_file(home, config)).filter(|file| file.is_file())
}

/// Written under another name first, so a half-made one is never played.
struct Draft {
    path: PathBuf,
    file: PathBuf,
}

impl Draft {
    fn new(file: PathBuf) -> Self {
        let mut number = [0; 4];
        let _ = crypto::random(&mut number);
        Self { path: file.with_extension(format!("wav.{}.tmp", crypto::hex(&number).to_lowercase())), file }
    }

    fn keep(self) -> Result<()> {
        Ok(fs::rename(&self.path, &self.file)?)
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// On a thread of its own: the voices want a single-threaded apartment, and take their time. One at a time: two that speak at once
/// can end the whole program.
fn apart<T: Send>(home: &Home, work: impl FnOnce() -> Result<T> + Send) -> Option<T> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let result = std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            fs::create_dir_all(home.sounds().join("spoken"))?;
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let result = work();
            if com {
                unsafe { CoUninitialize() };
            }
            result
        });
        thread.join()
    });
    match result {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            home.log(format!("Speech: {}", error.message().trim()));
            None
        }
        Err(_) => {
            home.log("Speech: failed.");
            None
        }
    }
}

fn tokens(home: &Home) -> Vec<ISpObjectToken> {
    let all = |category: PCWSTR| -> Result<Vec<ISpObjectToken>> {
        unsafe {
            let voices: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)?;
            voices.SetId(category, false)?;
            let list: IEnumSpObjectTokens = voices.EnumTokens(PCWSTR::null(), PCWSTR::null())?;
            let mut count = 0;
            list.GetCount(&mut count)?;
            (0..count).map(|index| list.Item(index)).collect()
        }
    };
    let mut found = all(SPCAT_VOICES).unwrap_or_default();
    match all(NEWER_VOICES) {
        Ok(newer) => found.extend(newer),
        Err(error) => home.log(format!("Newer voices: {}", error.message().trim())),
    }
    found
}

fn taken(text: PWSTR) -> String {
    let string = unsafe { String::from_utf16_lossy(text.as_wide()) };
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    string
}

/// Says it into a file. A voice that isn't there any more is no reason to say nothing: then it's Windows' own choice.
fn say(home: &Home, text: &str, voice_id: Option<&str>, rate: i32, file: &Path) -> Result<()> {
    let format = WAVEFORMATEX {
        wFormatTag: 1, // plain samples
        nChannels: 1,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        let voice: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_ALL)?;
        let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL)?;
        if let Some(wanted) = voice_id
            && let Some(token) =
                tokens(home).into_iter().find(|token| token.GetId().map(taken).is_ok_and(|id| id.eq_ignore_ascii_case(wanted)))
        {
            voice.SetVoice(&token)?;
        }
        stream.BindToFile(&HSTRING::from(file), SPFM_CREATE_ALWAYS, Some(&WAVE_FORMAT), Some(&format), 0)?;
        voice.SetOutput(&stream, false)?;
        voice.SetRate(rate.clamp(-10, 10))?;
        voice.Speak(&HSTRING::from(text), SPF_IS_NOT_XML.0 as u32, None)?;
        stream.Close()
    }
}

/// The samples in a WAV file.
fn samples(wave: &[u8]) -> &[u8] {
    let mut rest = wave.get(12..).unwrap_or_default();
    while let Some((head, after)) = rest.split_first_chunk::<8>() {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if head.starts_with(b"data") {
            return &after[..size.min(after.len())];
        }
        rest = after.get(size.saturating_add(size & 1)..).unwrap_or_default();
    }
    &[]
}

/// Without the silence at either end.
fn trim(samples: &[u8]) -> &[u8] {
    let loud = |pair: &[u8; 2]| i16::from_le_bytes(*pair).unsigned_abs() > 400;
    let pairs = samples.as_chunks::<2>().0;
    let (Some(first), Some(last)) = (pairs.iter().position(loud), pairs.iter().rposition(loud)) else { return &[] };
    // And a tenth of a second for the last sound to die away.
    pairs[first..pairs.len().min(last + RATE as usize / 10)].as_flattened()
}

pub(crate) fn wave_file(samples: &[u8], rate: u32) -> Vec<u8> {
    let size = samples.len() as u32;
    let mut wave = Vec::with_capacity(44 + samples.len());
    for part in
        [b"RIFF".as_slice(), &(36 + size).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &1u16.to_le_bytes()]
    {
        wave.extend_from_slice(part);
    }
    for part in
        [rate.to_le_bytes().as_slice(), &(rate * 2).to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &size.to_le_bytes()]
    {
        wave.extend_from_slice(part);
    }
    wave.extend_from_slice(samples);
    wave
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn windows_can_say_things() {
        let home = Scratch::new();
        let voices = voices(&home);
        if voices.is_empty() {
            return; // no voices on this PC
        }
        let mut names: Vec<&str> = voices.iter().map(|voice| voice.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), voices.len());

        let mut config = VigilConfig {
            voice: AlarmVoice::Spoken,
            voice_text: Some("Step away from the computer.".into()),
            voice_name: Some(voices[voices.len() - 1].id.clone()),
            count_sound: CountSound::Spoken,
            ..Default::default()
        };
        assert_eq!(said(&home, &config), None);
        prepare_speech(&home, &config);
        assert!(fs::metadata(said(&home, &config).unwrap()).unwrap().len() > 20_000, "{}", home.log_text());
        let count = fs::read(counted(&home, &config).unwrap()).unwrap();
        let count = samples(&count).as_chunks::<2>().0;
        assert_eq!(count.len(), 11 * RATE as usize); // ten to zero
        // Each number starts on its own second.
        for second in count.chunks(RATE as usize).take(10) {
            assert!(second[..RATE as usize / 10].iter().any(|pair| i16::from_le_bytes(*pair).unsigned_abs() > 400));
        }
        // A voice that's no longer there isn't a reason to say nothing.
        config.voice_name = Some("gone".into());
        config.count_sound = CountSound::None;
        prepare_speech(&home, &config);
        assert!(said(&home, &config).is_some());
        assert_eq!(fs::read_dir(home.sounds().join("spoken")).unwrap().count(), 3); // and nothing half-made
    }

    #[test]
    fn many_can_ask_at_once() {
        std::thread::scope(|scope| {
            for lane in 0..4 {
                scope.spawn(move || {
                    let home = Scratch::new();
                    for step in 0..4 {
                        let words = Some(format!("Step {step} away {lane}."));
                        let config = VigilConfig { voice: AlarmVoice::Spoken, voice_text: words, ..Default::default() };
                        prepare_speech(&home, &config);
                    }
                });
            }
        });
    }

    #[test]
    fn names_people_know() {
        assert_eq!(plain_name("Microsoft Zira Desktop - English (United States)"), "Zira (English, United States)");
        assert_eq!(plain_name("Someone Else"), "Someone Else");
    }

    #[test]
    fn a_recording_is_known_by_its_words() {
        let home = Scratch::new();
        let name = |config: &VigilConfig| said_file(&home, config).file_name().unwrap().to_string_lossy().into_owned();
        let usual = VigilConfig::default();
        // The first sixteen digits of the hash of the words, the voice and the speed.
        let hash = crypto::hex(&crypto::sha256(format!("{USUAL_WORDS}\n\n0").as_bytes())).to_lowercase();
        assert_eq!(name(&usual), format!("say-{}.wav", &hash[..16]));
        assert_ne!(name(&usual), name(&VigilConfig { voice_rate: 1, ..Default::default() }));
    }

    #[test]
    fn samples_from_a_file() {
        let loud = 5000i16.to_le_bytes();
        let mut sound = vec![0; 200];
        sound.extend(loud);
        sound.extend([0; 10_000]);
        let file = wave_file(&sound, RATE);
        assert_eq!(samples(&file), sound);
        assert_eq!(trim(&sound).len(), RATE as usize / 10 * 2);
        assert!(samples(b"RIFF").is_empty() && samples(&file[..30]).is_empty() && trim(&[0; 100]).is_empty());
    }
}

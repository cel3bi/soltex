//! How loud the speakers are. Turned up for the alarm and put back afterwards. How loud each was goes into a file while it's
//! turned up, so that it's put back even if Vigil dies first.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::home::Home;

/// How loud a device was.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Was {
    id: String,
    /// 0 to 1.
    level: f32,
    mute: bool,
}

/// The volume of the devices sound comes out of. Only [`Real`] is the PC's own.
pub(crate) trait Speakers: Send + Sync {
    /// The ones in use, if there are any.
    fn now(&self) -> Option<Was>;
    /// False if they aren't there any more.
    fn set(&self, to: &Was) -> bool;
}

/// Not in test builds at all.
#[cfg(not(test))]
pub(crate) struct Real;

#[cfg(not(test))]
mod real {
    use super::{Real, Speakers, Was};
    use crate::sound::{default_device, device_id, devices};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::System::Com::CLSCTX_ALL;
    use windows::core::HSTRING;

    impl Speakers for Real {
        fn now(&self) -> Option<Was> {
            let device = default_device().ok()?;
            unsafe {
                let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
                Some(Was {
                    id: device_id(&device).ok()?,
                    level: volume.GetMasterVolumeLevelScalar().ok()?,
                    mute: volume.GetMute().ok()?.as_bool(),
                })
            }
        }

        fn set(&self, to: &Was) -> bool {
            let set = || unsafe {
                let volume: IAudioEndpointVolume = devices()?.GetDevice(&HSTRING::from(&to.id))?.Activate(CLSCTX_ALL, None)?;
                volume.SetMasterVolumeLevelScalar(to.level, std::ptr::null())?;
                volume.SetMute(to.mute, std::ptr::null())
            };
            set().is_ok()
        }
    }
}

/// Nothing to turn up.
#[cfg(test)]
pub(crate) struct NoSpeakers;

#[cfg(test)]
impl Speakers for NoSpeakers {
    fn now(&self) -> Option<Was> {
        None
    }
    fn set(&self, _: &Was) -> bool {
        false
    }
}

/// Turns them up, and back. COM has to be up on the thread that uses it.
pub(crate) struct Volume {
    home: Home,
    speakers: Arc<dyn Speakers>,
    before: Vec<Was>,
}

impl Volume {
    pub(crate) fn new(home: &Home, speakers: Arc<dyn Speakers>) -> Self {
        Self { home: home.clone(), speakers, before: Vec::new() }
    }

    /// Unmutes the speakers and sets them to this, 0 to 1, remembering how they were.
    pub(crate) fn raise(&mut self, target: f32) {
        self.set(target, false);
    }

    /// Back up to this, if someone has turned them down, muted them or switched to others since [`Self::raise`].
    pub(crate) fn hold(&mut self, target: f32) {
        if !self.before.is_empty() {
            self.set(target, true);
        }
    }

    fn set(&mut self, target: f32, again: bool) {
        let Some(now) = self.speakers.now() else { return };
        let first = self.before.iter().all(|was| was.id != now.id);
        if first {
            self.before.push(now.clone());
            self.write();
        }
        if again && !first && !now.mute && now.level >= target - 0.02 {
            return;
        }
        let target = target.clamp(0.0, 1.0);
        if self.speakers.set(&Was { level: target, mute: false, id: now.id }) {
            let what = if again { "Someone changed the speakers; back" } else { "Speaker volume set" };
            self.home.log(format!("{what} to {} (was {}{}).", percent(target), percent(now.level), if now.mute { ", muted" } else { "" }));
        } else {
            self.home.log("Could not set volume.");
        }
    }

    fn write(&self) {
        let list: Vec<Value> = self.before.iter().map(|was| json!({ "Id": was.id, "Level": was.level, "Mute": was.mute })).collect();
        if let Err(error) = soltex_win::files::write_atomic(&file(&self.home), Value::from(list).to_string().as_bytes()) {
            self.home.log(format!("Volume file: {}", error.kind()));
        }
    }

    /// The way they were before [`Self::raise`].
    pub(crate) fn restore(&mut self) {
        if self.before.is_empty() {
            return;
        }
        for was in std::mem::take(&mut self.before) {
            put_back(&self.home, &*self.speakers, &was);
        }
        let _ = fs::remove_file(file(&self.home));
    }
}

/// The same for a Vigil that died with the volume turned up. COM has to be up on this thread.
pub(crate) fn recover(home: &Home, speakers: &dyn Speakers) {
    let Ok(text) = fs::read_to_string(file(home)) else { return };
    let Some(left) = read(&text) else {
        home.log("Volume file: unreadable");
        return;
    };
    let _ = fs::remove_file(file(home));
    for was in left {
        put_back(home, speakers, &was);
    }
}

fn file(home: &Home) -> PathBuf {
    home.folder().join("volume.json")
}

fn read(json: &str) -> Option<Vec<Was>> {
    let list = serde_json::from_str::<Value>(json).ok()?;
    let one = |value: &Value| {
        let was = Was {
            id: value.get("Id")?.as_str()?.to_owned(),
            level: value.get("Level")?.as_f64()? as f32,
            mute: value.get("Mute").and_then(Value::as_bool).unwrap_or(false),
        };
        (!was.id.is_empty() && (0.0..=1.0).contains(&was.level)).then_some(was)
    };
    Some(list.as_array()?.iter().filter_map(one).collect())
}

fn put_back(home: &Home, speakers: &dyn Speakers, was: &Was) {
    if speakers.set(was) {
        home.log(format!("Speaker volume restored to {}.", percent(was.level)));
    }
}

fn percent(level: f32) -> String {
    format!("{:.0}%", level * 100.0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use std::sync::Mutex;

    /// Two pairs of speakers. The first number says which are in use.
    pub(crate) struct Pretend(pub(crate) Mutex<(usize, [Was; 2])>);

    impl Pretend {
        pub(crate) fn new() -> Arc<Self> {
            let was = |id: &str, level, mute| Was { id: id.into(), level, mute };
            Arc::new(Self(Mutex::new((0, [was("desk", 0.35, true), was("headphones", 0.5, false)]))))
        }
        pub(crate) fn change(&self, level: f32, mute: bool) {
            let mut state = self.0.lock().unwrap();
            let which = state.0;
            (state.1[which].level, state.1[which].mute) = (level, mute);
        }
        pub(crate) fn levels(&self) -> [(f32, bool); 2] {
            self.0.lock().unwrap().1.each_ref().map(|was| (was.level, was.mute))
        }
    }

    impl Speakers for Pretend {
        fn now(&self) -> Option<Was> {
            let state = self.0.lock().unwrap();
            Some(state.1[state.0].clone())
        }
        fn set(&self, to: &Was) -> bool {
            let mut state = self.0.lock().unwrap();
            state.1.iter_mut().find(|was| was.id == to.id).map(|was| was.clone_from(to)).is_some()
        }
    }

    #[test]
    fn up_for_the_alarm_and_back_afterwards() {
        let home = Scratch::new();
        let speakers = Pretend::new();
        let mut volume = Volume::new(&home, speakers.clone());
        volume.hold(1.0); // not turned up yet
        assert_eq!(speakers.levels(), [(0.35, true), (0.5, false)]);
        volume.raise(0.9);
        assert_eq!(speakers.levels()[0], (0.9, false));
        speakers.change(0.1, true);
        volume.hold(0.9);
        assert_eq!(speakers.levels()[0], (0.9, false));
        speakers.0.lock().unwrap().0 = 1; // other speakers
        volume.hold(0.9);
        assert_eq!(speakers.levels(), [(0.9, false), (0.9, false)]);
        volume.restore();
        assert_eq!(speakers.levels(), [(0.35, true), (0.5, false)]);
        assert!(!file(&home).exists());
        let log = home.log_text();
        for line in [
            "Speaker volume set to 90% (was 35%, muted).",
            "Someone changed the speakers; back to 90% (was 10%, muted).",
            "Speaker volume restored to 50%.",
        ] {
            assert!(log.contains(line), "{log}");
        }
    }

    #[test]
    fn how_loud_it_was_survives_a_crash() {
        let home = Scratch::new();
        let speakers = Pretend::new();
        let mut volume = Volume::new(&home, speakers.clone());
        volume.raise(1.0);
        drop(volume); // nobody put it back
        recover(&home, &*speakers);
        assert_eq!(speakers.levels()[0], (0.35, true));
        assert!(!file(&home).exists());

        assert_eq!(read(r#"[null, {"Id":"","Level":0.5}, {"Id":"x","Level":7}]"#), Some(vec![]));
        for (json, stays) in [("nonsense", true), ("[]", false), (r#"[{"Id":"a device that is gone","Level":0.2,"Mute":false}]"#, false)] {
            fs::write(file(&home), json).unwrap();
            recover(&home, &*speakers);
            assert_eq!(file(&home).exists(), stays, "{json}");
        }
    }
}

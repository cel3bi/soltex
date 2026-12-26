//! Plays some of the alarm for an owner who's choosing it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::VigilConfig;
use crate::home::Home;
use crate::siren::{AlarmParts, Siren};
use crate::sound;
use crate::speech::prepare_speech;
use crate::volume::Speakers;

/// Some of the alarm the way these settings have it, at their volume. When it's over, or this goes, it stops and the volume is put
/// back.
pub struct SoundCheck {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SoundCheck {
    /// Starts soon: what Windows has to say is made first. `over` is told, from another thread, when it has ended by itself.
    #[cfg(not(test))]
    pub fn start(home: &Home, config: &VigilConfig, parts: AlarmParts, over: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with(home, config, parts, over, Arc::new(|| Box::new(sound::Speakers::new())), Arc::new(crate::volume::Real))
    }

    fn with(
        home: &Home,
        config: &VigilConfig,
        parts: AlarmParts,
        over: Arc<dyn Fn() + Send + Sync>,
        output: sound::Open,
        speakers: Arc<dyn Speakers>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, home) = (stop.clone(), home.clone());
        let config = VigilConfig { alarm_sound: true, ..config.clone() }; // asked for by name
        let thread = std::thread::Builder::new().name("Vigil sound check".into()).spawn(move || {
            prepare_speech(&home, &config);
            if !stopped.load(Relaxed) {
                let siren = Siren::start(&home, &config, parts, false, output, speakers);
                if let Some(siren) = &siren {
                    play(siren, parts, &stopped);
                }
            }
            if !stopped.load(Relaxed) {
                over();
            }
        });
        Self { stop, thread: thread.ok() }
    }

    pub fn is_over(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for SoundCheck {
    /// Doesn't wait for it, though it's quiet within a moment.
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

fn play(siren: &Siren, parts: AlarmParts, stopped: &AtomicBool) {
    let sleep = |time: Duration| {
        let started = Instant::now();
        while started.elapsed() < time && !stopped.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(20).min(time.saturating_sub(started.elapsed())));
        }
    };
    let (voice, count) =
        if parts == AlarmParts::VOICE || parts == AlarmParts::COUNT { siren.lengths(Duration::from_millis(600)) } else { (None, None) };
    if parts == AlarmParts::COUNT {
        siren.start_count();
        if siren.count_started() {
            sleep(whole(count));
        } else {
            for _ in 0..4 {
                siren.beep();
                sleep(Duration::from_secs(1));
            }
        }
    } else if parts == AlarmParts::VOICE {
        sleep(whole(voice));
    } else {
        sleep(Duration::from_secs(if parts == AlarmParts::ALL { 9 } else { 4 }));
    }
}

/// Long enough to hear all of it, within reason.
fn whole(length: Option<f64>) -> Duration {
    const MOST: f64 = 30.0;
    Duration::from_secs_f64(length.map_or(4.0, |seconds| (seconds + 0.25).min(MOST)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use crate::sound::Silent;
    use crate::volume::NoSpeakers;

    fn check(home: &Home, parts: AlarmParts, over: Arc<dyn Fn() + Send + Sync>) -> SoundCheck {
        let config = VigilConfig { alarm_sound: false, ..Default::default() };
        SoundCheck::with(home, &config, parts, over, Arc::new(|| Box::new(Silent::new())), Arc::new(NoSpeakers))
    }

    #[test]
    fn it_ends_by_itself_and_says_so() {
        let home = Scratch::new();
        let over = Arc::new(AtomicBool::new(false));
        let told = over.clone();
        let playing = check(&home, AlarmParts::ALARM, Arc::new(move || told.store(true, Relaxed)));
        let started = Instant::now();
        while !playing.is_over() {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(over.load(Relaxed) && started.elapsed() > Duration::from_secs(3));
        assert!(home.log_text().contains("Siren started") && home.log_text().contains("Siren stopped."));
    }

    #[test]
    fn it_stops_when_nobody_wants_it_any_more() {
        let home = Scratch::new();
        let playing = check(&home, AlarmParts::ALL, Arc::new(|| panic!("it didn't end by itself")));
        let started = Instant::now();
        while !home.log_text().contains("Siren started") {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(playing);
        while !home.log_text().contains("Siren stopped.") {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn how_long_a_recording_is_heard() {
        assert_eq!(whole(None), Duration::from_secs(4));
        assert_eq!(whole(Some(2.0)), Duration::from_millis(2250));
        assert_eq!(whole(Some(300.0)), Duration::from_secs(30));
    }
}

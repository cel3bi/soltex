//! Requests to Sonar, one at a time. A change only counts once Sonar reports it back.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::http::{TOO_LARGE, escape};
use super::protocol::{ChannelId, ChatMix, ChatMixState, SonarSession, SonarSnapshot, parse_app_device, parse_flag, parse_sessions};
use crate::devices::{Direction, same_id};
use crate::error::{Error, Result};

/// Sonar switches a moment after it accepts a change. How often it is asked again, and how long between.
const LOOKS: u32 = 4;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 200 });

pub(crate) const NOT_SWITCHED: &str = "Sonar has not confirmed an active route to the requested device.";
pub(crate) const UNKNOWN_DEVICE: &str = "Choose an available physical device with the correct audio direction.";

/// One of Sonar's local services. Paths are relative and already escaped.
pub trait SonarApi: Send {
    fn get(&mut self, path: &str) -> Result<String>;
    fn put(&mut self, path: &str) -> Result<()>;
}

/// What this PC says about Sonar.
pub trait SonarPc: Send {
    fn is_installed(&self) -> bool;
    /// The services that may be Sonar's; empty when it isn't running. Requests end early once `stop` is set.
    fn candidates(&mut self, stop: &Arc<AtomicBool>) -> Result<Vec<Box<dyn SonarApi>>>;
}

/// How sending an app to a channel went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SonarRoute {
    /// The app plays there now.
    Playing,
    /// Windows keeps the choice, but the app hasn't moved its open sound.
    Saved,
    NotConfirmed,
}

impl SonarRoute {
    pub fn text(self) -> &'static str {
        match self {
            Self::Playing => "Active audio route confirmed",
            Self::Saved => "Policy confirmed · restart playback or select this device in the app",
            Self::NotConfirmed => "Route was not confirmed",
        }
    }
}

pub(super) struct Client {
    api: Box<dyn SonarApi>,
    stop: Arc<AtomicBool>,
}

impl Client {
    /// Connects to the first service that answers like Sonar.
    pub fn connect(pc: &mut dyn SonarPc, stop: &Arc<AtomicBool>) -> Result<(Self, SonarSnapshot)> {
        let mut problem = None;
        for api in pc.candidates(stop)? {
            let mut client = Self { api, stop: stop.clone() };
            match client.snapshot() {
                Ok(snapshot) => return Ok((client, snapshot)),
                Err(error) => problem = Some(error),
            }
        }
        Err(problem
            .unwrap_or_else(|| Error::new("The installed Sonar engine is unavailable. Open SteelSeries GG, enable Sonar, and retry.")))
    }

    /// The channels and devices: three small answers.
    pub fn snapshot(&mut self) -> Result<SonarSnapshot> {
        let devices = self.api.get("AudioDevices")?;
        let routes = self.api.get("ClassicRedirections")?;
        let volumes = self.api.get("VolumeSettings/classic")?;
        SonarSnapshot::parse(&devices, &routes, &volumes)
    }

    /// The apps. Much more work for Sonar than the rest, and the answer grows for as long as Sonar runs.
    pub fn sessions(&mut self) -> Result<Vec<SonarSession>> {
        match self.api.get("AudioDeviceRouting") {
            Ok(answer) => parse_sessions(&answer),
            Err(error) if error.message() == TOO_LARGE => {
                Err(Error::new("Sonar's app list has grown too large to read. Restart SteelSeries GG to see apps here again."))
            }
            Err(error) => Err(error),
        }
    }

    pub fn chat_mix(&mut self) -> Result<ChatMix> {
        ChatMix::parse(&self.api.get("v1/ChatMix")?)
    }

    /// Whether Sonar itself switches to another device when one goes away.
    pub fn own_fallback(&mut self) -> Result<bool> {
        parse_flag(&self.api.get("FallbackSettings/isEnabled")?)
    }

    pub fn set_volume(&mut self, channel: ChannelId, volume: f32) -> Result<SonarSnapshot> {
        self.change(
            &format!("VolumeSettings/classic/{}/Volume/{volume}", channel.role()),
            |after| after.channel(channel).is_some_and(|channel| (channel.volume - volume).abs() < 0.001),
            "Sonar did not confirm the requested level.",
        )
    }

    pub fn set_muted(&mut self, channel: ChannelId, muted: bool) -> Result<SonarSnapshot> {
        self.change(
            &format!("VolumeSettings/classic/{}/Mute/{muted}", channel.role()),
            |after| after.channel(channel).is_some_and(|channel| channel.muted == muted),
            "Sonar did not confirm the requested mute state.",
        )
    }

    /// Plays a channel on another device, or all four playback channels with `linked`; for the microphone, listens to it.
    pub fn set_output(&mut self, channel: ChannelId, device_id: &str, linked: bool) -> Result<SonarSnapshot> {
        if channel == ChannelId::Master && !linked {
            return Err(Error::new("Choose a channel first."));
        }
        if channel == ChannelId::Mic && linked {
            return Err(Error::new("Microphone input cannot be linked to playback outputs."));
        }
        let before = self.snapshot()?;
        let target = before.devices.iter().find(|device| {
            same_id(&device.id, device_id) && !device.is_virtual && device.is_active && device.direction == channel.direction()
        });
        // Sonar's own spelling of the id from here on.
        let Some(id) = target.map(|device| device.id.clone()) else {
            return Err(Error::new(UNKNOWN_DEVICE));
        };
        // A channel that is turned off can't confirm anything.
        let affected = if linked { before.playback() } else { vec![channel] };
        self.change(
            &format!("ClassicRedirections/{}/deviceId/{}", if linked { "render" } else { channel.bus() }, escape(&id)),
            |after| {
                affected.iter().all(|channel| {
                    let channel = after.channel(*channel);
                    channel.is_some_and(|channel| channel.is_running && channel.device_id.as_deref().is_some_and(|now| same_id(now, &id)))
                })
            },
            NOT_SWITCHED,
        )
    }

    /// Sends one app's sound to a channel. `seen` are the sessions the person saw; when none is left, the process id may
    /// already belong to another app. Also returns the apps afterwards.
    pub fn route_app(
        &mut self,
        process_id: u32,
        direction: Direction,
        seen: &[String],
        channel: ChannelId,
    ) -> Result<(SonarRoute, Vec<SonarSession>)> {
        if process_id == 0 {
            return Err(Error::new("System sounds cannot be assigned as an application."));
        }
        let is_app = |session: &SonarSession| session.process_id == process_id && session.direction == direction;
        if !self.sessions()?.iter().any(|session| is_app(session) && seen.contains(&session.id)) {
            return Err(Error::new("This audio session ended or changed. Refresh and select the current application again."));
        }
        let before = self.snapshot()?;
        let target = before.channel(channel).and_then(|channel| channel.virtual_device_id.clone());
        let target = target.filter(|_| channel != ChannelId::Master && channel.direction() == direction && before.channel_ready(channel));
        let target = target.ok_or_else(|| Error::new("The selected audio channel is unavailable."))?;
        let flow = if direction == Direction::Output { "render" } else { "capture" };
        self.api.put(&format!("AudioDeviceRouting/{flow}/{}/{process_id}", escape(&target)))?;
        let saved = parse_app_device(&self.api.get(&format!("AudioDeviceRouting/{flow}/{process_id}"))?)?;
        let after = self.sessions()?;
        let mut playing = after.iter().filter(|session| is_app(session) && session.is_playing).peekable();
        let moved = playing.peek().is_some() && playing.all(|session| same_id(&session.device_id, &target));
        let outcome = if moved {
            SonarRoute::Playing
        } else if same_id(&saved, &target) {
            SonarRoute::Saved
        } else {
            SonarRoute::NotConfirmed
        };
        Ok((outcome, after))
    }

    pub fn set_chat_mix(&mut self, balance: f32) -> Result<ChatMix> {
        if self.chat_mix()?.state != ChatMixState::Adjustable {
            return Err(Error::new("ChatMix requires Game and Chat on the same output and software control enabled."));
        }
        self.api.put(&format!("v1/ChatMix?balance={balance}"))?;
        let after = self.chat_mix()?;
        if (after.balance - balance).abs() > 0.002 {
            return Err(Error::new("Sonar did not confirm the ChatMix balance."));
        }
        Ok(after)
    }

    fn change(&mut self, path: &str, confirmed: impl Fn(&SonarSnapshot) -> bool, failure: &str) -> Result<SonarSnapshot> {
        self.api.put(path)?;
        let mut looks = 0;
        loop {
            let after = self.snapshot()?;
            looks += 1;
            if confirmed(&after) {
                return Ok(after);
            }
            if looks >= LOOKS || self.stop.load(Ordering::Relaxed) {
                return Err(Error::new(failure));
            }
            std::thread::sleep(PAUSE);
        }
    }
}

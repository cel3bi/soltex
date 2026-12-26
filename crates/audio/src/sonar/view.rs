//! What the Sonar page shows for a snapshot.

use super::protocol::{ChannelId, SonarSession, SonarSnapshot};
use crate::devices::{DeviceChoice, Direction, same_id};
use crate::names::{self, Hardware};

/// One app with sound in Sonar, with all its sessions in one direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SonarApp {
    pub process_id: u32,
    pub name: String,
    pub direction: Direction,
    /// The channel it plays into; `None` when it plays elsewhere or in several places.
    pub channel: Option<ChannelId>,
    /// The channels it can be sent to right now.
    pub channels: Vec<ChannelId>,
    pub status: &'static str,
    pub(super) session_ids: Vec<String>,
}

impl SonarSnapshot {
    /// The real devices Sonar can play on or listen to.
    pub fn choices(&self, direction: Direction) -> Vec<DeviceChoice> {
        let real = self.devices.iter().filter(|device| !device.is_virtual && device.is_active && device.direction == direction);
        DeviceChoice::list(real.map(|device| {
            let kind = names::kind(&device.full_name, direction, Hardware::default());
            (device.id.as_str(), device.full_name.as_str(), kind)
        }))
    }

    /// The name of the device a channel uses.
    pub fn device_name(&self, id: ChannelId) -> String {
        if id == ChannelId::Master {
            return "All playback channels".to_owned();
        }
        let device = self.channel(id).and_then(|channel| channel.device_id.as_deref());
        let device = device.and_then(|id| self.devices.iter().find(|device| same_id(&device.id, id)));
        device.map_or("Device unavailable", |device| names::short(&device.full_name)).to_owned()
    }

    /// Whether another device can be chosen for the channel. Works while its current device is away.
    pub fn can_choose_device(&self, id: ChannelId) -> bool {
        id != ChannelId::Master
            && self.in_use(id)
            && self.devices.iter().any(|device| !device.is_virtual && device.is_active && device.direction == id.direction())
    }

    pub fn channel_status(&self, id: ChannelId) -> &'static str {
        match self.channel(id) {
            Some(_) if !self.in_use(id) => "This channel is turned off",
            Some(channel) if self.channel_ready(id) => match channel {
                channel if channel.muted => "Muted",
                _ if id == ChannelId::Master => "Playback master",
                _ => "Route active",
            },
            _ => "Route unavailable",
        }
    }

    /// The apps with sound, by name.
    pub(super) fn apps(&self, sessions: &[SonarSession]) -> Vec<SonarApp> {
        let mut groups: Vec<Vec<&SonarSession>> = Vec::new();
        for session in sessions {
            let same = |group: &&mut Vec<&SonarSession>| {
                group.first().is_some_and(|first| first.process_id == session.process_id && first.direction == session.direction)
            };
            match groups.iter_mut().find(same) {
                Some(group) => group.push(session),
                None => groups.push(vec![session]),
            }
        }
        let mut apps: Vec<SonarApp> = groups.iter().filter_map(|group| self.app(group)).collect();
        apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.process_id, app.direction));
        apps
    }

    fn app(&self, sessions: &[&SonarSession]) -> Option<SonarApp> {
        let first = sessions.first()?;
        let active: Vec<&&SonarSession> = sessions.iter().filter(|session| session.is_playing).collect();
        let one_device = |sessions: &[&&SonarSession]| {
            let id = &sessions.first()?.device_id;
            sessions.iter().all(|session| same_id(&session.device_id, id)).then(|| id.clone())
        };
        let device = if active.is_empty() { one_device(&sessions.iter().collect::<Vec<_>>()) } else { one_device(&active) };
        let channels = if sessions.iter().all(|session| session.id.is_empty()) {
            Vec::new()
        } else {
            let fits = |id: &ChannelId| *id != ChannelId::Master && id.direction() == first.direction && self.channel_ready(*id);
            ChannelId::ALL.into_iter().filter(fits).collect()
        };
        let channel = device.as_deref().and_then(|device| {
            let own = self.channels.iter().find(|channel| channel.virtual_device_id.as_deref().is_some_and(|own| same_id(own, device)));
            own.map(|channel| channel.id)
        });
        let status = if sessions.iter().any(|session| session.routing_error) {
            "Windows reported a routing error"
        } else if active.is_empty() {
            "Idle audio session"
        } else if device.is_none() {
            "Active sessions on different devices"
        } else if channel.is_some_and(|channel| channels.contains(&channel)) {
            "Active session on this channel"
        } else {
            "Active on another Windows device"
        };
        let mut session_ids: Vec<String> = sessions.iter().map(|session| &session.id).filter(|id| !id.is_empty()).cloned().collect();
        session_ids.sort();
        session_ids.dedup();
        Some(SonarApp {
            process_id: first.process_id,
            name: first.name.clone(),
            direction: first.direction,
            channel,
            channels,
            status,
            session_ids,
        })
    }
}

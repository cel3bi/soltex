//! Switches Sonar's linked output by a priority list when devices come and go, and steps back as soon as someone chooses
//! something else, here or in SteelSeries GG.

use std::time::Instant;

use super::protocol::{ChannelId, SonarSnapshot};
use super::settings::{AutomaticOutput, KnownOutput, contains};
use crate::devices::{Device, DeviceState, Direction, OutputPreferences, OutputReason, pick_output, same_id};
use crate::names::Hardware;

const OFF: &str = "Automatic output selection is off.";
const ON: &str = "Configured linked output priorities are enabled.";
const CONFIRMED: &str = "Linked output confirmed · ";

pub(super) struct Automatic {
    pub settings: AutomaticOutput,
    pub status: String,
    /// The device just switched to, so Sonar reporting it isn't taken for someone's choice.
    pub expected: Option<String>,
    pub last_switch: Option<Instant>,
}

impl Automatic {
    pub fn new(settings: AutomaticOutput) -> Self {
        let mut automatic = Self { settings, status: String::new(), expected: None, last_switch: None };
        automatic.reset_status();
        automatic
    }

    pub fn reset_status(&mut self) {
        self.status = if self.settings.enabled { ON } else { OFF }.to_owned();
    }

    /// Learns from what Sonar reports. `true` when the settings changed and should be saved.
    pub fn observe(&mut self, now: &SonarSnapshot, linked: bool) -> bool {
        let before = self.settings.clone();
        let settings = &mut self.settings;
        for device in now.devices.iter().filter(|device| !device.is_virtual && device.direction == Direction::Output) {
            match settings.known.iter_mut().find(|known| same_id(&known.id, &device.id)) {
                Some(known) => known.name.clone_from(&device.full_name),
                None => settings.known.push(KnownOutput { id: device.id.clone(), name: device.full_name.clone() }),
            }
        }
        let is = |id: &Option<String>, current: &str| id.as_deref().is_some_and(|id| same_id(id, current));
        match now.linked_output() {
            Some(current) => {
                let excluded = contains(&settings.excluded, current);
                if !is(&settings.last_seen, current) {
                    if settings.last_seen.is_some() && !is(&self.expected, current) {
                        // Someone chose this in SteelSeries GG or another app; that wins over the list.
                        settings.manual = Some(current.to_owned());
                        settings.on_hold = excluded;
                    }
                    settings.last_seen = Some(current.to_owned());
                }
                if settings.on_hold && linked && !excluded {
                    // The channels are together again, so there is nothing left to wait for.
                    settings.on_hold = false;
                }
                if is(&self.expected, current) {
                    self.expected = None;
                }
            }
            None if settings.enabled && !settings.on_hold => {
                settings.on_hold = true;
                self.status = "Automatic output selection paused: the playback channels use different outputs.".to_owned();
            }
            None => {}
        }
        self.settings != before
    }

    /// Takes over a choice made here.
    pub fn chosen(&mut self, channel: ChannelId, device_id: &str, linked: bool) {
        if channel == ChannelId::Mic {
            return;
        }
        let settings = &mut self.settings;
        settings.manual = Some(device_id.to_owned());
        settings.on_hold = !linked || contains(&settings.excluded, device_id);
        if linked {
            settings.last_seen = Some(device_id.to_owned());
        } else {
            settings.independent.insert(channel.bus().to_owned(), device_id.to_owned());
        }
    }

    /// Where the linked output should go now, or `None` to leave it.
    pub fn decide(&mut self, now: &SonarSnapshot, linked: bool) -> Option<(String, OutputReason)> {
        let settings = &self.settings;
        if !settings.enabled {
            return None;
        }
        if !linked {
            self.status = "Automatic output selection paused for an independent or excluded selection.".to_owned();
            return None;
        }
        // Different outputs put it on hold with a reason of its own.
        let current = now.linked_output()?;
        if settings.on_hold {
            self.status = "Automatic output selection paused for an independent or excluded selection.".to_owned();
            return None;
        }
        if !now.in_use(ChannelId::Master) {
            self.status = "Automatic selection waits for Sonar playback channels.".to_owned();
            return None;
        }
        let preferences = OutputPreferences {
            priority: &settings.priority,
            excluded: &settings.excluded,
            manual: settings.manual.as_deref(),
            return_to_preferred: settings.return_to_preferred,
        };
        let devices: Vec<Device> = now
            .devices
            .iter()
            .filter(|device| !device.is_virtual)
            .map(|device| {
                let state = if device.is_active { DeviceState::Active } else { DeviceState::Unplugged };
                Device::new(&device.id, &device.full_name, device.direction, state, Hardware::default())
            })
            .collect();
        let pick = pick_output(&preferences, &devices, Some(current));
        let Some(id) = pick.id else {
            self.status = "No configured playback device is available; saved priorities are retained.".to_owned();
            return None;
        };
        if same_id(&id, current) {
            if !self.status.starts_with(CONFIRMED) {
                self.status = ON.to_owned();
            }
            return None;
        }
        Some((id, pick.reason))
    }

    pub fn confirmed(&mut self, reason: OutputReason) {
        self.status = format!("{CONFIRMED}{}", reason.name());
    }

    /// Stops switching, and says why.
    pub fn stop(&mut self, why: String) {
        self.settings.enabled = false;
        self.expected = None;
        self.status = why;
    }
}

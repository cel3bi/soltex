//! A Sonar made of its own answers, for tests here and in the app. It behaves like the real one and changes nothing.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::client::{SonarApi, SonarPc};
use crate::error::{Error, Result};
use crate::worker::lock;

const BUSES: [&str; 5] = ["game", "chat", "media", "aux", "mic"];
const ROLES: [&str; 5] = ["game", "chatRender", "media", "aux", "chatCapture"];

/// A Sonar that behaves like the real one, made of its own answers.
pub struct Engine {
    pub installed: bool,
    pub running: bool,
    pub devices: Vec<Value>,
    pub routes: Vec<Value>,
    pub volumes: Value,
    pub apps: Value,
    pub chat_mix: Value,
    pub fallback: bool,
    /// Accepts changes but doesn't carry them out.
    pub ignores: bool,
    /// Fails to list apps, with this message.
    pub apps_fail: Option<&'static str>,
    /// Doesn't move apps that already play.
    pub apps_stay: bool,
    pub asked: Vec<String>,
    pub changes: Vec<String>,
}

pub fn device(id: &str, name: &str, flow: &str, role: &str, own: bool) -> Value {
    json!({ "id": id, "friendlyName": name, "dataFlow": flow, "role": role, "state": "active", "isVad": own })
}

impl Default for Engine {
    fn default() -> Self {
        let own = "SteelSeries Sonar (SteelSeries Sonar Virtual Audio Device)";
        // The microphone has a playback device with the same role as its recording device.
        let mut devices = vec![device("mic-monitor", own, "render", "chatCapture", true)];
        for (index, role) in ROLES.iter().enumerate() {
            devices.push(device(&format!("virtual-{index}"), own, if index == 4 { "capture" } else { "render" }, role, true));
        }
        devices.push(device("{phones}", "Headphones (Studio 5)", "render", "none", false));
        devices.push(device("{speakers}", "Speakers (USB Speaker)", "render", "none", false));
        devices.push(device("{mic}", "Microphone (Desk Mic)", "capture", "none", false));
        devices.push(device("{webcam}", "Microphone (Webcam)", "capture", "none", false));
        let route = |bus: &&str| json!({ "id": bus, "deviceId": if *bus == "mic" { "{mic}" } else { "{phones}" }, "isRunning": true });
        let level = |volume: f64, muted: bool| json!({ "classic": { "volume": volume, "muted": muted } });
        Self {
            installed: true,
            running: true,
            devices,
            routes: BUSES.iter().map(route).collect(),
            volumes: json!({
                "masters": level(0.73, true),
                "devices": ROLES.iter().map(|role| ((*role).to_owned(), level(0.41, false))).collect::<serde_json::Map<_, _>>(),
            }),
            apps: json!([{ "deviceId": "virtual-0", "dataFlow": "render", "audioSessions": [
                { "id": "session-a", "processId": 42, "displayName": "Example", "processName": "example.exe", "state": "active", "isSystemSound": false },
                { "id": "session-b", "processId": 43, "displayName": "", "processName": "other.exe", "state": "inactive", "isSystemSound": false,
                  "routingErrorDetected": true },
                { "id": "sounds", "processId": 0, "displayName": "System", "processName": "", "state": "active", "isSystemSound": true },
            ] }]),
            chat_mix: json!({ "balance": 0.0, "state": "enabled" }),
            fallback: false,
            ignores: false,
            apps_fail: None,
            apps_stay: false,
            asked: Vec::new(),
            changes: Vec::new(),
        }
    }
}

impl Engine {
    pub fn set_active(&mut self, id: &str, active: bool) {
        for device in self.devices.iter_mut().filter(|device| device["id"] == id) {
            device["state"] = if active { "active" } else { "notPresent" }.into();
        }
    }

    /// As if someone turned Sonar off in SteelSeries GG.
    pub fn turn_off(&mut self) {
        for index in 0..5 {
            self.set_active(&format!("virtual-{index}"), false);
        }
    }

    /// As if someone chose it in SteelSeries GG.
    pub fn play_on(&mut self, bus: Option<&str>, id: &str) {
        for route in &mut self.routes {
            if bus.map_or(route["id"] != "mic", |bus| route["id"] == bus) {
                route["deviceId"] = id.into();
            }
        }
    }

    pub fn output(&self, bus: usize) -> &str {
        self.routes[bus]["deviceId"].as_str().unwrap()
    }

    fn put(&mut self, path: &str) {
        self.changes.push(path.to_owned());
        if self.ignores {
            return;
        }
        let path = path.replace("%7B", "{").replace("%7D", "}");
        if let Some(balance) = path.strip_prefix("v1/ChatMix?balance=") {
            self.chat_mix["balance"] = balance.parse::<f64>().unwrap().into();
            return;
        }
        match path.split('/').collect::<Vec<_>>()[..] {
            ["VolumeSettings", "classic", role, what, value] => {
                let level = if role == "Master" { &mut self.volumes["masters"] } else { &mut self.volumes["devices"][role] };
                let value: Value = serde_json::from_str(value).unwrap();
                level["classic"][if what == "Volume" { "volume" } else { "muted" }] = value;
            }
            ["ClassicRedirections", "render", "deviceId", id] => self.play_on(None, id),
            ["ClassicRedirections", bus, "deviceId", id] => self.play_on(Some(bus), id),
            ["AudioDeviceRouting", _, id, _] if !self.apps_stay => self.apps[0]["deviceId"] = id.into(),
            ["AudioDeviceRouting", ..] => {}
            _ => panic!("unknown request {path}"),
        }
    }

    fn get(&mut self, path: &str) -> String {
        self.asked.push(path.to_owned());
        match path {
            "AudioDevices" => Value::Array(self.devices.clone()).to_string(),
            "ClassicRedirections" => Value::Array(self.routes.clone()).to_string(),
            "VolumeSettings/classic" => self.volumes.to_string(),
            "AudioDeviceRouting" => self.apps.to_string(),
            "FallbackSettings/isEnabled" => self.fallback.to_string(),
            "v1/ChatMix" => self.chat_mix.to_string(),
            // The device the last change asked for.
            _ if path.starts_with("AudioDeviceRouting/") => {
                let last = self.changes.last().map_or("", |change| change.split('/').nth(2).unwrap());
                if self.ignores { String::new() } else { last.to_owned() }
            }
            _ => panic!("unknown request {path}"),
        }
    }
}

#[derive(Clone)]
pub struct Pc(pub Arc<Mutex<Engine>>);

impl SonarPc for Pc {
    fn is_installed(&self) -> bool {
        lock(&self.0).installed
    }

    fn candidates(&mut self, _: &Arc<AtomicBool>) -> Result<Vec<Box<dyn SonarApi>>> {
        // The first service belongs to Sonar too, but isn't the one with the channels.
        struct Other;
        impl SonarApi for Other {
            fn get(&mut self, _: &str) -> Result<String> {
                Ok("{}".to_owned())
            }
            fn put(&mut self, path: &str) -> Result<()> {
                panic!("{path} went to the wrong service")
            }
        }
        if !lock(&self.0).running {
            return Ok(Vec::new());
        }
        Ok(vec![Box::new(Other), Box::new(self.clone())])
    }
}

impl SonarApi for Pc {
    fn get(&mut self, path: &str) -> Result<String> {
        let mut engine = lock(&self.0);
        match engine.apps_fail {
            _ if !engine.running => Err(Error::new("Sonar didn't answer.")),
            Some(why) if path == "AudioDeviceRouting" => Err(Error::new(why)),
            _ => Ok(engine.get(path)),
        }
    }

    fn put(&mut self, path: &str) -> Result<()> {
        let mut engine = lock(&self.0);
        if !engine.running {
            return Err(Error::new("Sonar didn't answer."));
        }
        engine.put(path);
        Ok(())
    }
}

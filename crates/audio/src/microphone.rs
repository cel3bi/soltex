//! Microphone setup decisions and the microphone test verdict. Pure data: nothing here opens a device.

use crate::devices::{Device, DeviceState, Direction, same_id};
use crate::levels::{dbfs, peak_dbfs};
use crate::names;

/// A device as microphone setup sees it. The audio engine adds the link between the two ends of a virtual cable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub is_input: bool,
    pub is_active: bool,
    /// The same for both ends of one virtual cable; `None` for a physical device or when it isn't known.
    pub cable: Option<String>,
}

impl From<&Device> for Endpoint {
    fn from(device: &Device) -> Self {
        Self {
            id: device.id.clone(),
            name: device.full_name.clone(),
            is_input: device.direction == Direction::Input,
            is_active: device.state == DeviceState::Active,
            cable: None,
        }
    }
}

/// A line in a setup list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub available: bool,
    /// For destinations: the input name other apps choose to hear the voice.
    pub receiving: Option<String>,
}

/// Which hardware input to take: `None` keeps the device's stereo, otherwise the 0-based input.
pub const INPUTS: [(Option<u8>, &str); 3] = [
    (None, "All inputs (keep the device's stereo)"),
    (Some(0), "Input 1 only, sent to both sides"),
    (Some(1), "Input 2 only, sent to both sides"),
];

/// Virtual devices (cables, Sonar, mixers) are not offered as the physical microphone.
pub fn is_virtual(endpoint: &Endpoint) -> bool {
    endpoint.cable.is_some()
        || ["VB-Audio", "Virtual", "CABLE", "Sonar", "Voicemeeter"].iter().any(|word| names::contains(&endpoint.name, word))
}

/// Connected physical microphones, plus the saved one when it is away.
pub fn microphones(endpoints: &[Endpoint], keep: Option<&str>) -> Vec<Choice> {
    let eligible: Vec<&Endpoint> = endpoints.iter().filter(|e| e.is_input && e.is_active && !is_virtual(e)).collect();
    let labels = names::numbered(eligible.iter().map(|e| e.name.as_str()));
    let mut choices: Vec<Choice> =
        eligible.iter().zip(labels).map(|(e, label)| Choice { id: e.id.clone(), label, available: true, receiving: None }).collect();
    add_missing(&mut choices, endpoints, keep, true);
    choices
}

/// Playback devices another app can pick as a microphone, because something played into them comes out of an input.
pub fn destinations(endpoints: &[Endpoint], keep: Option<&str>) -> Vec<Choice> {
    let outputs: Vec<&Endpoint> = endpoints.iter().filter(|e| !e.is_input && e.is_active && !names::contains(&e.name, "Sonar")).collect();
    let labels = names::numbered(outputs.iter().map(|e| e.name.as_str()));
    let mut choices: Vec<Choice> = outputs
        .iter()
        .zip(labels)
        .filter_map(|(output, label)| {
            let receiving = receiving_input(output, endpoints)?;
            Some(Choice { id: output.id.clone(), label, available: true, receiving: Some(receiving.name.clone()) })
        })
        .collect();
    add_missing(&mut choices, endpoints, keep, false);
    choices
}

/// The input other apps select to hear what is played into `destination`: the other end of the same cable when that is
/// known, otherwise by the way cables are named ("CABLE Input (…)" comes out of "CABLE Output (…)").
pub fn receiving_input<'a>(destination: &Endpoint, endpoints: &'a [Endpoint]) -> Option<&'a Endpoint> {
    if destination.is_input {
        return None;
    }
    let best = |matches: &dyn Fn(&Endpoint) -> bool| {
        endpoints.iter().filter(|e| e.is_input && matches(e)).reduce(|best, e| if e.is_active && !best.is_active { e } else { best })
    };
    if destination.cable.is_some()
        && let Some(paired) = best(&|e| e.cable == destination.cable)
    {
        return Some(paired);
    }
    let bracket = destination.name.find('(').unwrap_or(destination.name.len());
    let (head, tail) = destination.name.split_at(bracket);
    let input = head.to_ascii_lowercase().rfind("input")?;
    let expected = format!("{}Output{}{tail}", &head[..input], &head[input + "input".len()..]).to_lowercase();
    best(&|e| e.name.to_lowercase() == expected)
}

/// The saved microphone, otherwise the most likely real one: audio interfaces before webcams and capture cards. Windows'
/// default input is no help when it is a virtual device, which is common.
pub fn suggest_microphone<'a>(microphones: &'a [Choice], current: Option<&str>) -> Option<&'a str> {
    let saved = current.and_then(|id| microphones.iter().find(|m| same_id(&m.id, id)));
    if let Some(saved) = saved.filter(|m| m.available) {
        return Some(&saved.id);
    }
    microphones
        .iter()
        .filter(|m| m.available)
        .reduce(|best, m| if likelihood(&m.label) > likelihood(&best.label) { m } else { best })
        .or(saved)
        .map(|m| m.id.as_str())
}

fn likelihood(name: &str) -> i32 {
    const INTERFACES: &[&str] = &[
        "Focusrite",
        "Scarlett",
        "Clarett",
        "Analog",
        "Audient",
        "MOTU",
        "Universal Audio",
        "Apollo",
        "Volt",
        "SSL",
        "UMC",
        "Behringer",
        "PreSonus",
        "Steinberg",
        "Yamaha",
        "RODE",
        "RØDE",
        "Shure",
        "Wave:",
        "GoXLR",
        "XLR",
        "Line In",
        "Mic In",
        "Interface",
    ];
    const UNLIKELY: &[&str] =
        &["Webcam", "Camera", "Cam)", "USB2.0 Device", "Capture", "HDMI", "Stereo Mix", "What U Hear", "Wave Out", "Monitor"];
    let count = |words: &[&str]| words.iter().filter(|word| names::contains(name, word)).count() as i32;
    count(INTERFACES) - count(UNLIKELY)
}

/// The hardware input to start a first setup with. A two-input interface ("Analogue 1 + 2") delivers a microphone on one
/// input only; taking both would put the voice on one side, and voice apps would make it quieter. So input 1 is suggested
/// there, and the test then confirms or moves it. Other devices keep all their inputs.
pub fn suggest_input(microphone_name: Option<&str>) -> Option<u8> {
    let name: Vec<char> = microphone_name?.chars().filter(|c| !c.is_whitespace()).collect();
    let digit = |index: Option<usize>| index.and_then(|index| name.get(index)).is_some_and(char::is_ascii_digit);
    let pair = name.windows(3).enumerate().any(|(at, part)| part == ['1', '+', '2'] && !digit(at.checked_sub(1)) && !digit(Some(at + 3)));
    pair.then_some(0)
}

/// The saved destination, otherwise the usual cable, otherwise the first one there is.
pub fn suggest_destination<'a>(destinations: &'a [Choice], current: Option<&str>) -> Option<&'a str> {
    let is_cable = |d: &&Choice| d.available && d.receiving.as_deref().is_some_and(|name| name.to_lowercase().starts_with("cable output"));
    current
        .and_then(|id| destinations.iter().find(|d| same_id(&d.id, id)))
        .or_else(|| destinations.iter().find(is_cable))
        .or_else(|| destinations.iter().find(|d| d.available))
        .map(|d| d.id.as_str())
}

fn add_missing(choices: &mut Vec<Choice>, endpoints: &[Endpoint], keep: Option<&str>, is_input: bool) {
    let Some(keep) = keep.filter(|id| !id.is_empty()) else { return };
    if choices.iter().any(|choice| same_id(&choice.id, keep)) {
        return;
    }
    let name = endpoints.iter().find(|e| e.is_input == is_input && same_id(&e.id, keep)).map_or("Saved device", |e| e.name.as_str());
    choices.push(Choice { id: keep.to_owned(), label: format!("{name} (not connected)"), available: false, receiving: None });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    NoSignal,
    Silent,
    Quiet,
    Good,
    TooLoud,
    WrongInput,
    OneSideOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestResult {
    pub verdict: Verdict,
    pub title: String,
    pub advice: String,
    pub peak_dbfs: f64,
    /// The 0-based input the voice was loudest on.
    pub loudest_input: Option<usize>,
}

/// Speech should peak between −30 and −3 dBFS; below −50 dBFS counts as no voice at all.
const SILENT_BELOW: f64 = -50.0;
const QUIET_BELOW: f64 = -30.0;
const TOO_LOUD_FROM: f64 = -1.0;
const CHANNEL_GAP: f64 = 20.0;

/// Collects what a microphone test heard into one verdict a person can act on.
#[derive(Clone, Debug, Default)]
pub struct MicrophoneTest {
    loudest: Vec<f32>,
    frames: u64,
    observations: u32,
}

impl MicrophoneTest {
    /// The peak of each hardware input since the last call, and how many frames arrived in total.
    pub fn observe(&mut self, peaks: &[f32], total_frames: u64) {
        if self.loudest.len() < peaks.len() {
            self.loudest.resize(peaks.len(), 0.0);
        }
        for (loudest, peak) in self.loudest.iter_mut().zip(peaks) {
            if peak.is_finite() {
                *loudest = loudest.max(peak.abs());
            }
        }
        self.frames = self.frames.max(total_frames);
        self.observations += 1;
    }

    /// One level for the whole device, when its inputs can't be told apart.
    pub fn observe_level(&mut self, peak: Option<f32>) {
        if let Some(peak) = peak.filter(|peak| peak.is_finite()) {
            self.observe(&[peak], self.frames + 1);
        }
    }

    pub fn observations(&self) -> u32 {
        self.observations
    }

    /// `configured_input` is the 0-based input the microphone is set to use, `None` for all.
    pub fn result(&self, configured_input: Option<usize>) -> TestResult {
        let Some(loudest) = (0..self.loudest.len())
            .reduce(|best, i| if self.loudest[i] > self.loudest[best] { i } else { best })
            .filter(|_| self.frames > 0)
        else {
            return TestResult {
                verdict: Verdict::NoSignal,
                title: "No sound arrived".into(),
                advice: "Windows opened the microphone but delivered no audio. Check that the device is not in use exclusively by another app, then try again.".into(),
                peak_dbfs: -90.0,
                loudest_input: None,
            };
        };
        let level_of = |input: usize| peak_dbfs(self.loudest[input]);
        let peak = level_of(loudest);
        let level = format!("{} dBFS", dbfs(peak));
        let result =
            |verdict, title: String, advice: String| TestResult { verdict, title, advice, peak_dbfs: peak, loudest_input: Some(loudest) };
        if peak < SILENT_BELOW {
            let advice = format!(
                "Your voice did not register (loudest {level}). Check the cable and the gain knob on your interface; dynamic microphones need a lot of gain."
            );
            return TestResult { loudest_input: None, ..result(Verdict::Silent, "Nothing heard".into(), advice) };
        }
        let voice = loudest + 1;
        match configured_input {
            Some(chosen) if chosen < self.loudest.len() && chosen != loudest && peak - level_of(chosen) >= CHANNEL_GAP => {
                let listening = chosen + 1;
                return result(
                    Verdict::WrongInput,
                    format!("Your voice is on input {voice}"),
                    format!("The path listens to input {listening}, which stayed quiet. Change setup and choose input {voice}."),
                );
            }
            None if self.loudest.len() == 2 && peak - level_of(1 - loudest) >= CHANNEL_GAP => {
                return result(
                    Verdict::OneSideOnly,
                    format!("Your voice is only on input {voice}"),
                    format!(
                        "People would hear you in one ear. Change setup and choose “input {voice} only” so both sides carry your voice."
                    ),
                );
            }
            _ => {}
        }
        if peak >= TOO_LOUD_FROM {
            let advice = format!("Your voice reached the top of the scale ({level}) and may distort. Turn the gain knob down a little.");
            result(Verdict::TooLoud, "Too loud".into(), advice)
        } else if peak < QUIET_BELOW {
            let advice = format!(
                "The loudest sound reached {level}. If that was your normal speaking voice, raise the gain until speech peaks around −12 dBFS."
            );
            result(Verdict::Quiet, "Quiet".into(), advice)
        } else {
            let advice = format!("The loudest sound reached {level}, a healthy speaking level with room before distortion.");
            result(Verdict::Good, "Sounds good".into(), advice)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(id: &str, name: &str, is_input: bool, is_active: bool, cable: Option<&str>) -> Endpoint {
        Endpoint { id: id.into(), name: name.into(), is_input, is_active, cable: cable.map(str::to_owned) }
    }

    fn endpoints() -> Vec<Endpoint> {
        vec![
            endpoint("interface", "Analog 1 + 2 (USB Audio Interface)", true, true, None),
            endpoint("webcam", "Microphone (USB2.0 Device)", true, true, None),
            endpoint("unplugged", "Microphone (Old Headset)", true, false, None),
            endpoint("cable-in", "CABLE Input (VB-Audio Virtual Cable)", false, true, Some("cable")),
            endpoint("cable-out", "CABLE Output (VB-Audio Virtual Cable)", true, true, Some("cable")),
            endpoint("sonar-mic", "SteelSeries Sonar - Microphone (SteelSeries Sonar Virtual Audio Device)", true, true, None),
            endpoint("sonar-chat", "SteelSeries Sonar - Chat (SteelSeries Sonar Virtual Audio Device)", false, true, None),
            endpoint("speakers", "Speakers (USB Audio Interface)", false, true, None),
        ]
    }

    fn ids(choices: &[Choice]) -> Vec<&str> {
        choices.iter().map(|choice| choice.id.as_str()).collect()
    }

    #[test]
    fn setup_offers_connected_physical_microphones_and_keeps_the_saved_one() {
        assert_eq!(ids(&microphones(&endpoints(), None)), ["interface", "webcam"]);
        let kept = microphones(&endpoints(), Some("unplugged"));
        assert_eq!(ids(&kept), ["interface", "webcam", "unplugged"]);
        assert_eq!((kept[2].available, kept[2].label.as_str()), (false, "Microphone (Old Headset) (not connected)"));
        assert_eq!(microphones(&endpoints(), Some("gone")).last().unwrap().label, "Saved device (not connected)");
        let twins = [endpoint("a", "Mic", true, true, None), endpoint("b", "Mic", true, true, None)];
        assert_eq!(microphones(&twins, None).iter().map(|m| m.label.as_str()).collect::<Vec<_>>(), ["Mic", "Mic (2)"]);
    }

    #[test]
    fn destinations_are_outputs_other_apps_can_hear() {
        let destinations = destinations(&endpoints(), None);
        assert_eq!(ids(&destinations), ["cable-in"]);
        assert_eq!(destinations[0].receiving.as_deref(), Some("CABLE Output (VB-Audio Virtual Cable)"));
        assert_eq!(suggest_destination(&destinations, None), Some("cable-in"));
        assert_eq!(suggest_destination(&[], Some("x")), None);
    }

    #[test]
    fn the_interface_is_suggested_over_a_webcam_or_capture_card() {
        let mut list = endpoints();
        list.swap(0, 1);
        list.insert(1, endpoint("card", "Capture Input terminal (AC Interface)", true, true, None));
        let choices = microphones(&list, None);
        assert_eq!(suggest_microphone(&choices, None), Some("interface"));
        assert_eq!(suggest_microphone(&choices, Some("webcam")), Some("webcam"));
        assert_eq!(suggest_microphone(&choices, Some("gone")), Some("interface"));
        let only_saved = microphones(&[], Some("gone"));
        assert_eq!(suggest_microphone(&only_saved, Some("gone")), Some("gone"));
    }

    #[test]
    fn only_a_two_input_interface_suggests_input_one() {
        assert_eq!(suggest_input(Some("Analogue 1 + 2 (USB Interface)")), Some(0));
        assert_eq!(suggest_input(Some("Analog 1+2 (USB Interface)")), Some(0));
        assert_eq!(suggest_input(Some("Microphone (USB2.0 Device)")), None);
        assert_eq!(suggest_input(Some("Analogue 11 + 12 (USB Interface)")), None);
        assert_eq!(suggest_input(None), None);
    }

    #[test]
    fn cables_pair_by_identity_first_and_by_name_otherwise() {
        let list = [
            endpoint("a-in", "CABLE-A Input (VB-Audio Cable A)", false, true, None),
            endpoint("a-out", "CABLE-A Output (VB-Audio Cable A)", true, true, None),
            endpoint("out", "CABLE Output (VB-Audio Virtual Cable)", true, true, None),
            endpoint("own", "Own transport", false, true, Some("own")),
            endpoint("own-mic", "Processed voice", true, true, Some("own")),
        ];
        assert_eq!(receiving_input(&list[0], &list).unwrap().id, "a-out");
        assert_eq!(receiving_input(&list[3], &list).unwrap().id, "own-mic");
        assert_eq!(receiving_input(&list[1], &list), None);
        assert_eq!(receiving_input(&endpoint("s", "Speakers (X)", false, true, None), &list), None);
    }

    fn assess(peaks: &[f32], configured: Option<usize>) -> TestResult {
        let mut test = MicrophoneTest::default();
        test.observe(&peaks.iter().map(|peak| peak / 2.0).collect::<Vec<_>>(), 4800);
        test.observe(peaks, 9600);
        test.result(configured)
    }

    #[test]
    fn a_test_ends_in_one_verdict() {
        assert_eq!(MicrophoneTest::default().result(Some(1)).verdict, Verdict::NoSignal);
        let one_side = assess(&[0.0005, 0.3], None);
        assert_eq!((one_side.verdict, one_side.loudest_input), (Verdict::OneSideOnly, Some(1)));
        let wrong = assess(&[0.0005, 0.3], Some(0));
        assert_eq!((wrong.verdict, wrong.title.as_str()), (Verdict::WrongInput, "Your voice is on input 2"));
        assert_eq!(assess(&[0.0005, 0.3], Some(1)).verdict, Verdict::Good);
        assert_eq!(assess(&[0.001, 0.002], Some(1)).verdict, Verdict::Silent);
        assert_eq!(assess(&[0.0005, 0.02], Some(1)).verdict, Verdict::Quiet);
        assert_eq!(assess(&[0.0005, 0.99], Some(1)).verdict, Verdict::TooLoud);
    }

    #[test]
    fn a_level_only_test_keeps_the_loudest_level() {
        let mut test = MicrophoneTest::default();
        test.observe_level(Some(0.1));
        test.observe_level(Some(0.3));
        test.observe_level(None);
        test.observe_level(Some(f32::NAN));
        assert_eq!((test.result(None).verdict, test.observations()), (Verdict::Good, 2));
    }
}

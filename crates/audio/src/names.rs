//! What a device is and what to call it.

use std::collections::HashMap;

use crate::devices::Direction;

/// What a person would call the device; the app picks its icon from this.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    Headphones,
    #[default]
    Speakers,
    Monitor,
    Microphone,
    /// Software only: a virtual cable, a mixer's channel, Sonar's devices.
    Virtual,
}

/// The kind of connection and jack Windows knows about, when it told.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hardware<'a> {
    /// Windows' name for the bus the device sits on ("USB", "HDAUDIO", "BTHENUM"; "ROOT" and "SWD" are software).
    pub bus: Option<&'a str>,
    /// Windows' endpoint form factor number.
    pub form: Option<u32>,
}

const FORM_HEADPHONES: u32 = 3;
const FORM_HEADSET: u32 = 5;
const FORM_DISPLAY: u32 = 9;

pub fn kind(name: &str, direction: Direction, hardware: Hardware<'_>) -> DeviceKind {
    if is_virtual(name, hardware.bus) {
        return DeviceKind::Virtual;
    }
    if direction == Direction::Input {
        return DeviceKind::Microphone;
    }
    let lower = name.to_lowercase();
    if ["headphone", "headset", "earphone", "earbud", "buds", "airpods"].iter().any(|hint| lower.contains(hint))
        || matches!(hardware.form, Some(FORM_HEADPHONES | FORM_HEADSET))
    {
        DeviceKind::Headphones
    } else if ["monitor", "display", "nvidia", "hdmi"].iter().any(|hint| lower.contains(hint))
        || lower.split(|c: char| !c.is_alphanumeric()).any(|word| word == "tv")
        || hardware.form == Some(FORM_DISPLAY)
    {
        DeviceKind::Monitor
    } else {
        DeviceKind::Speakers
    }
}

/// One of SteelSeries Sonar's own devices.
pub fn is_sonar(name: &str) -> bool {
    contains(name, "SteelSeries Sonar")
}

/// Software devices, not something you listen on or speak into. A person picking "my headphones" never means one.
/// The word "Virtual" alone isn't enough on a device that is really plugged in: some headsets are sold as
/// "Virtual Surround".
pub fn is_virtual(name: &str, bus: Option<&str>) -> bool {
    if is_sonar(name)
        || starts_with(name, "CABLE")
        || ["Voicemeeter", "VB-Audio", "VB-Cable", "Virtual Audio Cable", "Virtual Audio Driver"].iter().any(|word| contains(name, word))
    {
        return true;
    }
    let plugged_in = bus.is_some_and(|bus| !bus.eq_ignore_ascii_case("ROOT") && !bus.eq_ignore_ascii_case("SWD"));
    !plugged_in && contains(name, "Virtual")
}

/// The name without the driver or hardware in brackets ("Headphones (USB Audio Interface)" → "Headphones").
/// A name that is all brackets is kept.
pub fn without_hardware(name: &str) -> &str {
    match name.find(" (") {
        Some(bracket) if bracket > 0 => name[..bracket].trim_end(),
        _ => name,
    }
}

/// The part a person recognises: the product when Windows only says "Headphones", the given name otherwise.
pub fn short(name: &str) -> &str {
    let given = without_hardware(name);
    if given.len() == name.len() || !is_generic(given) {
        return given;
    }
    let product = name[given.len()..].trim_start().strip_prefix('(').map(|rest| rest.strip_suffix(')').unwrap_or(rest));
    match product.map(without_counter).map(str::trim) {
        Some(product) if !product.is_empty() && !is_generic_hardware(product) => product,
        _ => given,
    }
}

/// Short names for a list. Names that would read the same are shown in full, and numbered when even that is the same.
pub fn short_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let full: Vec<&str> = names.into_iter().collect();
    let shortened: Vec<&str> = full.iter().map(|name| short(name)).collect();
    let chosen: Vec<&str> = shortened
        .iter()
        .zip(&full)
        .map(|(name, full)| if shortened.iter().filter(|other| *other == name).count() > 1 { full } else { name })
        .copied()
        .collect();
    numbered(chosen)
}

/// Repeated names become "Name", "Name (2)", "Name (3)" in list order, never internal ids.
pub fn numbered<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    names
        .into_iter()
        .map(|name| {
            let count = seen.entry(name).or_default();
            *count += 1;
            if *count > 1 { format!("{name} ({count})") } else { name.to_owned() }
        })
        .collect()
}

/// A name safe to show: no control characters, trimmed, at most `longest` characters.
pub fn clean(raw: &str, longest: usize) -> Option<String> {
    let text: String = raw.chars().filter(|c| !c.is_control()).collect();
    let text: String = text.trim().chars().take(longest).collect();
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Windows adds "2- " in front of the product when the same device was plugged into another port before.
fn without_counter(product: &str) -> &str {
    match product.split_once('-') {
        Some((count, rest))
            if !count.is_empty() && count.len() <= 3 && count.bytes().all(|b| b.is_ascii_digit()) && rest.starts_with(' ') =>
        {
            rest.trim_start()
        }
        _ => product,
    }
}

/// Windows' own words for a kind of device, in the languages it is most used in.
fn is_generic(name: &str) -> bool {
    const WORDS: &[&str] = &[
        "headphones",
        "headphone",
        "headset",
        "headset earphone",
        "headset microphone",
        "headset mic",
        "earphones",
        "earphone",
        "speakers",
        "speaker",
        "microphone",
        "microphone array",
        "mic",
        "mic in",
        "line in",
        "line out",
        "line",
        "digital output",
        "digital audio",
        "output",
        "input",
        "analogue 1 + 2",
        "analog 1 + 2",
        "kopfhörer",
        "lautsprecher",
        "mikrofon",
        "headset-mikrofon",
        "casque",
        "écouteurs",
        "haut-parleurs",
        "haut-parleur",
        "auriculares",
        "altavoces",
        "micrófono",
        "cuffie",
        "altoparlanti",
        "microfono",
        "fones de ouvido",
        "alto-falantes",
        "microfone",
        "hoofdtelefoon",
        "luidsprekers",
        "microfoon",
        "słuchawki",
        "głośniki",
        "наушники",
        "динамики",
        "микрофон",
    ];
    WORDS.contains(&name.to_lowercase().as_str())
}

/// Names of sound chips and drivers, which tell a person nothing about the device.
fn is_generic_hardware(product: &str) -> bool {
    let lower = product.to_lowercase();
    ["high definition audio", "usb audio device", "usb pnp", "usb2.0 device", "usb audio codec", "hands-free", "bluetooth"]
        .iter()
        .any(|word| lower.contains(word))
        || ["realtek", "nvidia", "amd ", "intel", "conexant", "cirrus", "synaptics", "via "].iter().any(|word| lower.starts_with(word))
        || matches!(lower.as_str(), "usb audio" | "usb audio class 1.0" | "audio device")
}

pub(crate) fn contains(text: &str, word: &str) -> bool {
    text.to_lowercase().contains(&word.to_lowercase())
}

fn starts_with(text: &str, word: &str) -> bool {
    text.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(name: &str) -> DeviceKind {
        kind(name, Direction::Output, Hardware::default())
    }

    #[test]
    fn every_device_has_a_kind_from_its_name() {
        assert_eq!(output("Headphones (Studio 5)"), DeviceKind::Headphones);
        assert_eq!(output("27-inch Gaming (NVIDIA High Definition Audio)"), DeviceKind::Monitor);
        assert_eq!(output("Speakers (USB2.0 Device)"), DeviceKind::Speakers);
        assert_eq!(output("Living room TV (HD Audio)"), DeviceKind::Monitor);
        assert_eq!(output("Speakers (AirTVox)"), DeviceKind::Speakers, "'tv' inside a word is not a television");
        assert_eq!(kind("Line In (Mixer)", Direction::Input, Hardware::default()), DeviceKind::Microphone);
        assert_eq!(output("CABLE Input (VB-Audio Virtual Cable)"), DeviceKind::Virtual);
        assert_eq!(output("SteelSeries Sonar - Gaming (SteelSeries Sonar Virtual Audio Device)"), DeviceKind::Virtual);
    }

    #[test]
    fn windows_own_description_fills_in_what_the_name_does_not_say() {
        let form = |form| Hardware { bus: Some("HDAUDIO"), form: Some(form) };
        assert_eq!(kind("ULTRA 27 (Sound chip)", Direction::Output, form(9)), DeviceKind::Monitor);
        assert_eq!(kind("Kopfhörer (Studio 5)", Direction::Output, form(3)), DeviceKind::Headphones);
        assert_eq!(kind("Realtek Digital Output (Realtek)", Direction::Output, form(8)), DeviceKind::Speakers);
    }

    #[test]
    fn a_plugged_in_headset_named_virtual_is_not_a_cable() {
        let name = "Headphones (Virtual Surround Sound)";
        assert!(!is_virtual(name, Some("USB")));
        assert!(is_virtual(name, Some("ROOT")));
        assert!(is_virtual(name, None));
        assert!(is_virtual("CABLE Output (VB-Audio Virtual Cable)", Some("USB")));
        assert!(is_virtual("VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)", None));
        assert!(!is_virtual("Speakers (Cable Audio Ltd)", None));
    }

    #[test]
    fn short_names_keep_what_a_person_recognises() {
        assert_eq!(short("Headphones (Studio 5)"), "Studio 5");
        assert_eq!(short("Headphones (3- Studio 5)"), "Studio 5");
        assert_eq!(short("Kopfhörer (Studio 5)"), "Studio 5");
        assert_eq!(short("ULTRA 27 (NVIDIA High Definition Audio)"), "ULTRA 27");
        assert_eq!(short("Speakers (Realtek(R) Audio)"), "Speakers");
        assert_eq!(short("Desk speakers (Studio Interface)"), "Desk speakers", "a name someone chose is kept");
        assert_eq!(short("(Odd)"), "(Odd)");
        assert_eq!(short("Speakers"), "Speakers");
    }

    #[test]
    fn a_list_never_shows_the_same_name_twice() {
        let names = short_names([
            "Speakers (Realtek(R) Audio)",
            "Speakers (USB2.0 Device)",
            "Headphones (Studio 5)",
            "ULTRA 27 (NVIDIA A)",
            "ULTRA 27 (NVIDIA A)",
        ]);
        assert_eq!(
            names,
            ["Speakers (Realtek(R) Audio)", "Speakers (USB2.0 Device)", "Studio 5", "ULTRA 27 (NVIDIA A)", "ULTRA 27 (NVIDIA A) (2)"]
        );
        assert_eq!(numbered(["a", "b", "a", "a"]), ["a", "b", "a (2)", "a (3)"]);
        assert_eq!(without_hardware("Headphones (USB Audio Interface)"), "Headphones");
    }

    #[test]
    fn names_are_cleaned_before_they_are_shown() {
        assert_eq!(clean(" Head\u{0}pho\nnes ", 80).as_deref(), Some("Headphones"));
        assert_eq!(clean("\r\n", 80), None);
        assert_eq!(clean(&"x".repeat(100), 80).unwrap().len(), 80);
    }
}

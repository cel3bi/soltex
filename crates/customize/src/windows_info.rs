//! What this Windows is, and which protection its policies switch off. Read only.

use soltex_win::registry::{self, Hive, Value};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

fn version() -> OSVERSIONINFOW {
    let mut version = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    unsafe {
        let _ = RtlGetVersion(&mut version);
    }
    version
}

/// The build number, such as 26100; 0 when Windows doesn't say.
pub fn windows_build() -> u32 {
    version().dwBuildNumber
}

/// Such as "Windows 11 Home 24H2 (build 26100.2314)".
pub fn windows_description() -> String {
    let text = |name| match registry::read(Hive::LocalMachine, CURRENT_VERSION, name) {
        Ok(Some(Value::Text(text))) => text,
        _ => String::new(),
    };
    let version = version();
    if version.dwBuildNumber == 0 {
        return "Windows".into();
    }
    let revision = registry::read_u32(Hive::LocalMachine, CURRENT_VERSION, "UBR");
    describe(version.dwBuildNumber, &text("EditionID"), &text("DisplayVersion"), revision)
}

/// The registry's own product name still says Windows 10 on Windows 11, so the build decides.
fn describe(build: u32, edition: &str, display: &str, revision: Option<u32>) -> String {
    let family = if build >= 22000 { "Windows 11" } else { "Windows 10" };
    let edition = match edition {
        "Core" | "CoreSingleLanguage" | "CoreCountrySpecific" => "Home",
        "Professional" => "Pro",
        "EnterpriseS" => "Enterprise",
        other => other,
    };
    let revision = revision.map(|revision| format!(".{revision}")).unwrap_or_default();
    let name: Vec<&str> = [family, edition, display].into_iter().filter(|part| !part.is_empty()).collect();
    format!("{} (build {build}{revision})", name.join(" "))
}

/// A protection feature a policy on this PC switches off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyFinding {
    pub feature: &'static str,
    pub effect: &'static str,
}

/// Explains states such as "cloud protection is off" in plain words.
pub fn protection_policies() -> Vec<PolicyFinding> {
    findings(|path, name| registry::read_u32(Hive::LocalMachine, path, name))
}

fn findings(read: impl Fn(&str, &str) -> Option<u32>) -> Vec<PolicyFinding> {
    const SPYNET: &str = r"SOFTWARE\Policies\Microsoft\Windows Defender\Spynet";
    [
        (
            (SPYNET, "SpynetReporting", 0),
            "Cloud-delivered protection",
            "Microsoft Defender cannot ask the cloud about new threats, so brand-new malware is caught later.",
        ),
        ((SPYNET, "SubmitSamplesConsent", 2), "Automatic sample submission", "Suspicious files are never sent for analysis."),
        (
            (r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableSmartScreen", 0),
            "SmartScreen for apps and files",
            "Windows no longer warns before you run unrecognized downloads.",
        ),
        (
            (r"SOFTWARE\Policies\Microsoft\Windows\WTDS\Components", "ServiceEnabled", 0),
            "Enhanced phishing protection",
            "Windows no longer warns when you type your password into a suspicious site or app.",
        ),
        (
            (r"SOFTWARE\Policies\Microsoft\Windows Defender\Real-Time Protection", "DisableRealtimeMonitoring", 1),
            "Real-time protection",
            "Files are not scanned as they are opened or downloaded.",
        ),
    ]
    .into_iter()
    .filter(|((path, name, off), ..)| read(path, name) == Some(*off))
    .map(|(_, feature, effect)| PolicyFinding { feature, effect })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_windows() {
        assert_eq!(describe(26100, "Core", "24H2", Some(2314)), "Windows 11 Home 24H2 (build 26100.2314)");
        assert_eq!(describe(19045, "Professional", "22H2", None), "Windows 10 Pro 22H2 (build 19045)");
        assert_eq!(describe(22631, "", "", None), "Windows 11 (build 22631)");
        assert!(windows_build() >= 10240);
        assert!(windows_description().starts_with("Windows 1"));
    }

    #[test]
    fn finds_protection_switched_off_by_policy() {
        assert!(findings(|_, _| None).is_empty());
        let found = findings(|_, name| match name {
            "SpynetReporting" | "DisableRealtimeMonitoring" => Some(0),
            _ => None,
        });
        assert_eq!(found.iter().map(|f| f.feature).collect::<Vec<_>>(), ["Cloud-delivered protection"]);
    }
}

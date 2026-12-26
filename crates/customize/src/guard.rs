//! Values Soltex never changes, whatever a catalogue, a profile or a journal says: security, updates and integrity.

/// Fragments end at a key boundary, so `\Windows\System\` does not also match `\Windows\SystemSettings`.
const DENIED_PATHS: [&str; 17] = [
    r"\Windows Defender",
    r"\Microsoft Defender",
    r"\Windows Advanced Threat Protection",
    r"\WindowsFirewall",
    r"\SharedAccess",
    r"\WindowsUpdate",
    r"\Windows\CurrentVersion\Policies\System\",
    r"\Control\CI\",
    r"\DeviceGuard",
    r"\SecureBoot",
    r"\Windows Security Health",
    r"\WTDS",
    r"\Windows\System\",
    r"\AppHost",
    r"\Windows Error Reporting\Consent",
    r"\Lsa",
    r"\Explorer\Advanced\ShowSuperHidden",
];

const DENIED_NAMES: [&str; 5] = ["EnableLUA", "ConsentPromptBehaviorAdmin", "EnableSmartScreen", "SmartScreenEnabled", "ShowSuperHidden"];

/// What a refused write says.
pub const REFUSED: &str = "This setting protects your PC's security or updates, so this app will not change it.";

/// True for a value no per-user change may touch.
pub fn is_denied(path: &str, name: &str) -> bool {
    let full = format!(r"\{}\{name}", path.trim_matches('\\'));
    DENIED_PATHS.iter().any(|part| contains(&full, part)) || DENIED_NAMES.iter().any(|denied| denied.eq_ignore_ascii_case(name))
}

/// `text` contains `part`, whatever the letter case.
pub(crate) fn contains(text: &str, part: &str) -> bool {
    text.to_ascii_lowercase().contains(&part.to_ascii_lowercase())
}

pub(crate) fn starts_with(text: &str, start: &str) -> bool {
    text.get(..start.len()).is_some_and(|head| head.eq_ignore_ascii_case(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_security_update_and_integrity_values() {
        for (path, name) in [
            (r"Software\Policies\Microsoft\Windows Defender\Spynet", "SpynetReporting"),
            (r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableSmartScreen"),
            (r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System", "EnableLUA"),
            (r"software\microsoft\windows\currentversion\policies\system\", "Anything"),
            (r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU", "NoAutoUpdate"),
            (r"SYSTEM\CurrentControlSet\Control\CI\Policy", "VerifiedAndReputablePolicyState"),
            (r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ShowSuperHidden"),
            (r"SOFTWARE\Policies\Microsoft\WindowsFirewall\DomainProfile", "EnableFirewall"),
            (r"SYSTEM\CurrentControlSet\Control\SecureBoot\State", "UEFISecureBootEnabled"),
        ] {
            assert!(is_denied(path, name), r"not refused: {path}\{name}");
        }
        let settings = r"Software\Microsoft\Windows\CurrentVersion\SystemSettings\AccountNotifications";
        assert!(!is_denied(settings, "EnableAccountNotifications"), "SystemSettings is not System");
    }
}

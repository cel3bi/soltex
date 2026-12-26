//! Facts about this PC, and amounts written the way the app shows them.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use soltex_win::from_wide;
use soltex_win::registry::{self, Hive};
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL};
use windows::Win32::System::SystemInformation::{
    ComputerNameNetBIOS, GetComputerNameExW, GetPhysicallyInstalledSystemMemory, GetTickCount64,
};
use windows::core::{PCWSTR, PWSTR};

use crate::readings;

/// What doesn't change while the app runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PcFacts {
    pub computer: String,
    /// "Example 9 9900X · 24 logical processors"
    pub processor: String,
    /// Installed memory in bytes, part of which Windows may not be able to use.
    pub memory: Option<u64>,
}

pub fn pc_facts() -> PcFacts {
    let name = registry::read_text(Hive::LocalMachine, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString");
    PcFacts { computer: computer_name(), processor: processor_text(name.as_deref(), readings::processors()), memory: installed_memory() }
}

fn computer_name() -> String {
    let mut name = [0; 256];
    let mut length = name.len() as u32;
    match unsafe { GetComputerNameExW(ComputerNameNetBIOS, Some(PWSTR(name.as_mut_ptr())), &mut length) } {
        Ok(()) => from_wide(&name),
        Err(_) => "Unknown".into(),
    }
}

fn processor_text(name: Option<&str>, logical: u32) -> String {
    let name = name.map(str::trim).filter(|name| !name.is_empty()).unwrap_or("Unknown processor");
    format!("{name} · {}", units(u64::from(logical), "logical processor"))
}

fn installed_memory() -> Option<u64> {
    let mut kilobytes = 0;
    // The firmware's own table; a virtual machine may not have one.
    match unsafe { GetPhysicallyInstalledSystemMemory(&mut kilobytes) } {
        Ok(()) if kilobytes > 0 => kilobytes.checked_mul(1024),
        _ => readings::memory().map(|memory| memory.total),
    }
}

/// Since Windows started. With fast startup on, shutting down doesn't set it back.
pub fn uptime() -> Duration {
    Duration::from_millis(unsafe { GetTickCount64() })
}

/// "3 days, 4 hours" or "4 hours, 12 minutes"
pub fn uptime_text(up: Duration) -> String {
    let minutes = up.as_secs() / 60;
    let (days, hours) = (minutes / (24 * 60), minutes / 60 % 24);
    if days > 0 {
        format!("{}, {}", units(days, "day"), units(hours, "hour"))
    } else {
        format!("{}, {}", units(hours, "hour"), units(minutes % 60, "minute"))
    }
}

pub(crate) fn units(count: u64, unit: &str) -> String {
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// "1.4 GB"
pub fn bytes_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut value, mut unit) = (bytes as f64, 0);
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit > 0 && value < 10.0 {
        let tenths = (value * 10.0).round() / 10.0;
        format!("{tenths:.1} {}", UNITS[unit]).replace('.', &DECIMAL)
    } else {
        format!("{} {}", value.round(), UNITS[unit])
    }
}

/// "340 KB/s"
pub fn rate_text(bytes_per_second: u64) -> String {
    bytes_text(bytes_per_second) + "/s"
}

/// "Down 13 KB/s · Up 2.1 KB/s"
pub fn network_line(network: crate::Network) -> String {
    format!("Down {} · Up {}", rate_text(network.download), rate_text(network.upload))
}

/// The decimal sign this account uses.
static DECIMAL: LazyLock<String> = LazyLock::new(|| {
    let mut text = [0; 8];
    let length = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SDECIMAL, Some(&mut text)) };
    if length > 1 { from_wide(&text) } else { ".".into() }
});

/// "12 minutes ago"
pub(crate) fn ago_text(at: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(at).unwrap_or_default().as_secs() / 60;
    match minutes {
        0..2 => "just now".into(),
        2..120 => format!("{minutes} minutes ago"),
        120..2_880 => format!("{} hours ago", minutes / 60),
        _ => format!("{} days ago", minutes / (24 * 60)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        for (bytes, text) in [
            (0, "0 B"),
            (1_023, "1023 B"),
            (1_024, "1.0 KB"),
            (1_280, "1.3 KB"),
            (10 << 10, "10 KB"),
            (340 << 10, "340 KB"),
            (1_503_238_553, "1.4 GB"),
            (32 << 30, "32 GB"),
            (5_000 << 40, "5000 TB"),
        ] {
            assert_eq!(bytes_text(bytes), text.replace('.', &DECIMAL));
        }
        assert_eq!(network_line(crate::Network { download: 20 << 10, upload: 0 }), "Down 20 KB/s · Up 0 B/s");
    }

    #[test]
    fn times() {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        assert_eq!(uptime_text(minutes(0)), "0 hours, 0 minutes");
        assert_eq!(uptime_text(minutes(61)), "1 hour, 1 minute");
        assert_eq!(uptime_text(minutes(24 * 60 + 125)), "1 day, 2 hours");
        let now = SystemTime::now();
        for (ago, text) in [
            (1, "just now"),
            (2, "2 minutes ago"),
            (119, "119 minutes ago"),
            (120, "2 hours ago"),
            (47 * 60, "47 hours ago"),
            (49 * 60, "2 days ago"),
        ] {
            assert_eq!(ago_text(now - minutes(ago), now), text);
        }
        // A clock set back since then.
        assert_eq!(ago_text(now + minutes(90), now), "just now");
    }

    #[test]
    fn facts_about_this_pc() {
        assert_eq!(processor_text(Some(" Example 9 9900X  "), 24), "Example 9 9900X · 24 logical processors");
        assert_eq!(processor_text(Some(" "), 1), "Unknown processor · 1 logical processor");
        let facts = pc_facts();
        assert!(!facts.computer.is_empty() && facts.processor.contains(" · "));
        // Installed is never less than what Windows can use.
        assert!(facts.memory.unwrap() >= readings::memory().unwrap().total);
        assert!(uptime() > Duration::ZERO);
    }
}

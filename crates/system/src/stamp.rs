//! Times as the saved files write them: ISO 8601 in UTC with seven decimals, as in `2026-11-13T12:00:00.5000000+00:00`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serializer, de};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime};

/// 100-nanosecond steps in a second.
const SECOND: u64 = 10_000_000;
/// 1970 in 100-nanosecond steps since 1601, where Windows starts counting.
const UNIX: u64 = 116_444_736_000_000_000;

pub(crate) fn serialize<S: Serializer>(at: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format(*at))
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse(&text).ok_or_else(|| de::Error::custom("not a date and time"))
}

pub(crate) fn from_steps(steps: u64) -> SystemTime {
    let since = steps.saturating_sub(UNIX);
    UNIX_EPOCH + Duration::new(since / SECOND, (since % SECOND) as u32 * 100)
}

/// The date and time of day in UTC, and the 100-nanosecond steps within the second.
fn fields(at: SystemTime) -> (SYSTEMTIME, u64) {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let steps = UNIX + since.as_secs() * SECOND + u64::from(since.subsec_nanos()) / 100;
    let file = FILETIME { dwLowDateTime: steps as u32, dwHighDateTime: (steps >> 32) as u32 };
    let mut time = SYSTEMTIME::default();
    unsafe {
        let _ = FileTimeToSystemTime(&file, &mut time);
    }
    (time, steps % SECOND)
}

pub(crate) fn format(at: SystemTime) -> String {
    let (t, steps) = fields(at);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{steps:07}+00:00", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// `20261113-120000`, for a file name.
pub(crate) fn for_file_name(at: SystemTime) -> String {
    let (t, _) = fields(at);
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub(crate) fn parse(text: &str) -> Option<SystemTime> {
    let (day, rest) = text.split_once('T')?;
    let at = rest.find(['Z', '+', '-'])?;
    let (clock, offset) = rest.split_at(at);
    let minutes = match offset {
        "Z" => 0,
        _ => {
            let [hours, minutes] = numbers(&offset[1..], ':')?;
            let minutes = i64::from(hours) * 60 + i64::from(minutes);
            if offset.starts_with('-') { -minutes } else { minutes }
        }
    };
    let (clock, decimals) = clock.split_once('.').unwrap_or((clock, ""));
    let ([year, month, day], [hour, minute, second]) = (numbers(day, '-')?, numbers(clock, ':')?);
    build([year, month, day, hour, minute, second], decimals, minutes)
}

/// WMI's way of writing it: `20261113120000.500000+060`, the offset in minutes.
pub(crate) fn from_wmi(text: &str) -> Option<SystemTime> {
    if text.len() != 25 || !text.is_ascii() {
        return None;
    }
    let number = |from: usize, to: usize| text[from..to].parse::<u16>().ok();
    let parts = [number(0, 4)?, number(4, 6)?, number(6, 8)?, number(8, 10)?, number(10, 12)?, number(12, 14)?];
    let minutes = i64::from(number(22, 25)?);
    build(parts, &text[15..21], if text.as_bytes()[21] == b'-' { -minutes } else { minutes })
}

/// Refuses dates that don't exist.
fn build([year, month, day, hour, minute, second]: [u16; 6], decimals: &str, offset_minutes: i64) -> Option<SystemTime> {
    if !decimals.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let time = SYSTEMTIME { wYear: year, wMonth: month, wDay: day, wHour: hour, wMinute: minute, wSecond: second, ..Default::default() };
    let mut file = FILETIME::default();
    unsafe { SystemTimeToFileTime(&time, &mut file) }.ok()?;
    let steps = u64::from(file.dwHighDateTime) << 32 | u64::from(file.dwLowDateTime);
    let part = decimals.bytes().chain(std::iter::repeat(b'0')).take(7).fold(0, |all, b| all * 10 + u64::from(b - b'0'));
    Some(from_steps((steps + part).checked_add_signed(-offset_minutes * 60 * SECOND as i64)?))
}

fn numbers<const N: usize>(text: &str, separator: char) -> Option<[u16; N]> {
    let mut parts = text.split(separator);
    let mut found = [0; N];
    for slot in &mut found {
        *slot = parts.next().filter(|part| part.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()?;
    }
    parts.next().is_none().then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64, steps: u32) -> SystemTime {
        UNIX_EPOCH + Duration::new(seconds, steps * 100)
    }

    #[test]
    fn round_trips_known_times() {
        for (text, time) in [
            ("1970-01-01T00:00:00.0000000+00:00", at(0, 0)),
            ("2000-02-29T23:59:59.0000000+00:00", at(951_868_799, 0)),
            ("2026-11-13T12:00:00.5000000+00:00", at(1_794_571_200, 5_000_000)),
            ("2026-12-31T00:00:00.1234567+00:00", at(1_798_675_200, 1_234_567)),
        ] {
            assert_eq!(format(time), text);
            assert_eq!(parse(text), Some(time));
        }
        assert_eq!(for_file_name(at(1_794_571_200, 0)), "20261113-120000");
    }

    #[test]
    fn reads_shorter_and_other_offsets_and_refuses_nonsense() {
        let noon = Some(at(1_794_571_200, 0));
        for text in ["2026-11-13T12:00:00Z", "2026-11-13T14:00:00+02:00", "2026-11-13T07:30:00.0-04:30"] {
            assert_eq!(parse(text), noon, "{text}");
        }
        for text in [
            "",
            "2026-11-13",
            "2026-11-13T12:00:00",
            "2026-13-01T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026-11-13T25:00:00Z",
            "x-1-1T1:1:1Z",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn reads_wmi_times() {
        assert_eq!(from_wmi("20261113120000.500000+000"), Some(at(1_794_571_200, 5_000_000)));
        assert_eq!(from_wmi("20261113140000.000000+120"), Some(at(1_794_571_200, 0)));
        assert_eq!(from_wmi("20261113070000.000000-300"), Some(at(1_794_571_200, 0)));
        for text in ["", "00000000000000.000000+000", "2026111312000*.000000+000", "20261113120000.000000+00"] {
            assert_eq!(from_wmi(text), None, "{text}");
        }
    }
}

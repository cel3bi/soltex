//! Times, dates and rates the way Windows is set to show them.

use soltex_win::from_wide;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    DATE_LONGDATE, GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, LOCALE_SDECIMAL, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::PCWSTR;

/// Shown while there is no reading.
pub(crate) const NOTHING: &str = "–";

pub(crate) fn now() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

fn locale(what: u32) -> Option<Vec<u16>> {
    let mut buffer = [0_u16; 128];
    let length = unsafe { GetLocaleInfoEx(PCWSTR::null(), what, Some(&mut buffer)) };
    (length > 1).then(|| buffer[..length as usize].to_vec())
}

/// Hours and minutes in the person's short format.
pub(crate) fn time(now: &SYSTEMTIME) -> String {
    let mut buffer = [0_u16; 128];
    let length = unsafe {
        let pattern = locale(LOCALE_SSHORTTIME);
        let pattern = pattern.as_ref().map_or(PCWSTR::null(), |text| PCWSTR(text.as_ptr()));
        GetTimeFormatEx(PCWSTR::null(), TIME_FORMAT_FLAGS(0), Some(now), pattern, Some(&mut buffer))
    };
    if length > 0 { from_wide(&buffer) } else { format!("{:02}:{:02}", now.wHour, now.wMinute) }
}

/// The day in the person's long format.
pub(crate) fn date(now: &SYSTEMTIME) -> String {
    let mut buffer = [0_u16; 256];
    let length = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, Some(now), PCWSTR::null(), Some(&mut buffer), PCWSTR::null()) };
    if length > 0 { from_wide(&buffer) } else { format!("{}-{:02}-{:02}", now.wYear, now.wMonth, now.wDay) }
}

/// Milliseconds until just after the next whole minute.
pub(crate) fn until_next_minute(now: &SYSTEMTIME) -> u64 {
    // A leap second counts as the one before it.
    let into = u64::from(now.wSecond.min(59)) * 1000 + u64::from(now.wMilliseconds.min(999));
    60_000 - into + 5
}

pub(crate) fn percent(value: Option<f64>) -> String {
    value.filter(|value| value.is_finite()).map_or(NOTHING.to_owned(), |value| format!("{:.0}%", value.clamp(0.0, 100.0)))
}

/// "0 B/s", "9.5 KB/s", "13 MB/s".
pub(crate) fn rate(bytes_per_second: Option<f64>) -> String {
    let Some(mut value) = bytes_per_second.filter(|value| value.is_finite()) else { return NOTHING.to_owned() };
    value = value.max(0.0);
    let mut units = ["B", "KB", "MB", "GB", "TB"].into_iter();
    let mut unit = units.next().unwrap_or_default();
    // Rounded first, so 1023.7 B is 1.0 KB rather than 1024 B.
    while value.round() >= 1024.0
        && let Some(larger) = units.next()
    {
        value /= 1024.0;
        unit = larger;
    }
    let number = if unit == "B" || value >= 9.95 { format!("{value:.0}") } else { format!("{value:.1}").replace('.', &decimal()) };
    format!("{number} {unit}/s")
}

fn decimal() -> String {
    locale(LOCALE_SDECIMAL).map_or(".".to_owned(), |text| from_wide(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_wakes_just_after_the_minute() {
        let at = |second, milliseconds| SYSTEMTIME { wHour: 10, wSecond: second, wMilliseconds: milliseconds, ..Default::default() };
        assert_eq!(until_next_minute(&at(59, 500)), 505);
        assert_eq!(until_next_minute(&at(0, 0)), 60_005);
        assert_eq!(until_next_minute(&at(60, 0)), 1_005);
    }

    #[test]
    fn times_and_dates_are_not_empty() {
        let now = SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 25, wDayOfWeek: 5, wHour: 10, wMinute: 42, ..Default::default() };
        assert!(time(&now).contains("42"), "{}", time(&now));
        assert!(date(&now).contains("25"), "{}", date(&now));
    }

    #[test]
    fn rates_are_short() {
        let point = decimal();
        for (value, text) in [
            (0.0, "0 B/s".to_owned()),
            (1023.4, "1023 B/s".to_owned()),
            (1023.7, format!("1{point}0 KB/s")),
            (9.96 * 1024.0, "10 KB/s".to_owned()),
            (13_312.0, "13 KB/s".to_owned()),
            (3.0 * 1024.0 * 1024.0, format!("3{point}0 MB/s")),
            (9e18, "8185452 TB/s".to_owned()),
        ] {
            assert_eq!(rate(Some(value)), text);
        }
        assert_eq!((rate(None), rate(Some(f64::NAN)), rate(Some(-5.0))), ("–".into(), "–".into(), "0 B/s".into()));
        assert_eq!((percent(Some(12.4)), percent(Some(140.0)), percent(None)), ("12%".into(), "100%".into(), "–".into()));
    }
}

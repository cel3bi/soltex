//! Dates and times, the way files, logs and people want them.

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS,
};
use windows::Win32::System::SystemInformation::{GetSystemTimePreciseAsFileTime, GetTickCount64};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};
use windows::core::PCWSTR;

use soltex_win::{from_wide, wide};

use crate::config::{ClockHours, VigilConfig};

/// A moment in local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub ms: u16,
    /// Minutes ahead of UTC.
    pub offset: i32,
}

/// 100 ns steps since 1601, UTC.
pub(crate) fn utc_ticks() -> u64 {
    ticks(unsafe { GetSystemTimePreciseAsFileTime() })
}

/// The date and time, UTC.
pub(crate) fn utc_now() -> SYSTEMTIME {
    let mut now = SYSTEMTIME::default();
    let _ = unsafe { FileTimeToSystemTime(&file_time(utc_ticks()), &mut now) };
    now
}

/// Milliseconds since Windows started, time asleep included.
pub(crate) fn tick_ms() -> i64 {
    unsafe { GetTickCount64() as i64 }
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

fn file_time(ticks: u64) -> FILETIME {
    FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }
}

const MINUTE: i64 = 60 * 10_000_000;

impl Stamp {
    pub fn now() -> Self {
        Self::from_utc(utc_ticks())
    }

    pub fn from_utc(utc: u64) -> Self {
        let (mut system, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        let mut back = FILETIME::default();
        unsafe {
            let _ = FileTimeToSystemTime(&file_time(utc), &mut system);
            if SystemTimeToTzSpecificLocalTime(None, &system, &mut local).is_err() {
                local = system;
            }
            let _ = SystemTimeToFileTime(&local, &mut back);
        }
        let offset = (ticks(back) as i64 - (utc - utc % 10_000) as i64 + MINUTE / 2).div_euclid(MINUTE) as i32;
        Self {
            year: local.wYear,
            month: local.wMonth,
            day: local.wDay,
            hour: local.wHour,
            minute: local.wMinute,
            second: local.wSecond,
            ms: local.wMilliseconds,
            offset,
        }
    }

    /// Local time to UTC ticks. `None` if there is no such moment.
    pub fn to_utc(self) -> Option<u64> {
        let mut utc = SYSTEMTIME::default();
        let mut time = FILETIME::default();
        unsafe {
            // Checks the ranges too.
            SystemTimeToFileTime(&self.system(), &mut time).ok()?;
            TzSpecificLocalTimeToSystemTime(None, &self.system(), &mut utc).ok()?;
            SystemTimeToFileTime(&utc, &mut time).ok()?;
        }
        Some(ticks(time))
    }

    fn system(self) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: self.year,
            wMonth: self.month,
            wDay: self.day,
            wHour: self.hour,
            wMinute: self.minute,
            wSecond: self.second,
            wMilliseconds: self.ms,
            wDayOfWeek: 0,
        }
    }

    /// `2026-01-31 23:59:58.123 +01:00`
    pub(crate) fn log(self) -> String {
        let (sign, offset) = (if self.offset < 0 { '-' } else { '+' }, self.offset.abs());
        format!("{} {}.{:03} {sign}{:02}:{:02}", self.date(), self.time(), self.ms, offset / 60, offset % 60)
    }

    pub fn date(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn time(self) -> String {
        format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }

    /// `2026-01-31_23-59-58`, for file names.
    pub fn file(self) -> String {
        format!("{}_{:02}-{:02}-{:02}", self.date(), self.hour, self.minute, self.second)
    }
}

/// The time on the lock screen, the way the owner likes it. Without AM or PM.
pub fn time_text(config: &VigilConfig, now: Stamp) -> String {
    let pattern = match config.clock_hours {
        ClockHours::Twelve => "h:mm".to_owned(),
        ClockHours::TwentyFour => "HH:mm".to_owned(),
        ClockHours::System => system_pattern(),
    };
    let pattern = wide(if config.clock_seconds { pattern + ":ss" } else { pattern });
    let mut text = [0; 64];
    unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_FORMAT_FLAGS(0), Some(&now.system()), PCWSTR(pattern.as_ptr()), Some(&mut text)) };
    from_wide(&text)
}

/// The day on the lock screen, like "Wednesday, December 9", in Windows' language.
pub fn date_text(now: Stamp) -> String {
    let pattern = wide("dddd, MMMM d");
    let mut text = [0; 128];
    unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            ENUM_DATE_FORMATS_FLAGS(0),
            Some(&now.system()),
            PCWSTR(pattern.as_ptr()),
            Some(&mut text),
            PCWSTR::null(),
        )
    };
    from_wide(&text)
}

/// Hours and minutes the way Windows is set to show them.
fn system_pattern() -> String {
    let mut text = [0; 80];
    unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTTIME, Some(&mut text)) };
    let pattern = from_wide(&text).replace('t', "").trim().to_owned();
    if pattern.is_empty() { "HH:mm".to_owned() } else { pattern }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIGHT: Stamp = Stamp { year: 2026, month: 12, day: 9, hour: 14, minute: 7, second: 5, ms: 30, offset: 60 };

    #[test]
    fn written_for_files_and_logs() {
        assert_eq!(NIGHT.log(), "2026-12-09 14:07:05.030 +01:00");
        assert_eq!(Stamp { offset: -210, ..NIGHT }.log(), "2026-12-09 14:07:05.030 -03:30");
        assert_eq!(NIGHT.file(), "2026-12-09_14-07-05");
    }

    #[test]
    fn local_time_and_back() {
        let utc = utc_ticks() / 10_000 * 10_000;
        assert_eq!(Stamp::from_utc(utc).to_utc(), Some(utc));
        assert_eq!(Stamp { month: 13, ..NIGHT }.to_utc(), None);
        assert_eq!(Stamp { day: 31, month: 2, ..NIGHT }.to_utc(), None);
    }

    #[test]
    fn the_clock_the_owners_way() {
        let mut config = VigilConfig { clock_hours: ClockHours::Twelve, ..Default::default() };
        assert_eq!(time_text(&config, NIGHT), "2:07");
        config.clock_hours = ClockHours::TwentyFour;
        config.clock_seconds = true;
        assert_eq!(time_text(&config, NIGHT), "14:07:05");
        config.clock_hours = ClockHours::System;
        config.clock_seconds = false;
        assert!(time_text(&config, NIGHT).ends_with("07"));
        assert!(date_text(NIGHT).contains('9'));
    }
}

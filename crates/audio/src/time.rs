//! Times as Windows counts them (100 ns steps since 1601) and as the saved files write them (ISO 8601).

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const SECOND: u64 = 10_000_000;
const DAY: u64 = 86_400 * SECOND;
/// Days from 1601-01-01 to 1970-01-01.
const UNIX_DAYS: u64 = 134_774;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(pub u64);

impl Time {
    pub fn now() -> Self {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Self(UNIX_DAYS * DAY + since.as_secs() * SECOND + u64::from(since.subsec_nanos()) / 100)
    }

    pub fn to_system_time(self) -> SystemTime {
        let ticks = self.0.saturating_sub(UNIX_DAYS * DAY);
        UNIX_EPOCH + std::time::Duration::new(ticks / SECOND, (ticks % SECOND) as u32 * 100)
    }

    fn write(self) -> String {
        let (days, rest) = (self.0 / DAY, self.0 % DAY);
        let (year, month, day) = civil(days as i64 - UNIX_DAYS as i64);
        let seconds = rest / SECOND;
        let mut text = format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
        if !rest.is_multiple_of(SECOND) {
            let fraction = format!(".{:07}", rest % SECOND);
            text.push_str(fraction.trim_end_matches('0'));
        }
        text + "+00:00"
    }

    fn parse(text: &str) -> Option<Self> {
        let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<u32>().ok();
        let bytes = text.as_bytes();
        if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
            return None;
        }
        let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
        let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
        if year < 1601 || !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let mut rest = &text[19..];
        let mut fraction = 0;
        if let Some(after) = rest.strip_prefix('.') {
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            fraction = format!("{:0<7}", &after[..digits.min(7)]).parse::<u64>().ok()?;
            rest = &after[digits..];
        }
        let offset_minutes = match rest.as_bytes() {
            [] | [b'Z'] => 0,
            [sign @ (b'+' | b'-'), ..] if rest.len() == 6 => {
                let minutes = rest.get(1..3)?.parse::<i64>().ok()? * 60 + rest.get(4..6)?.parse::<i64>().ok()?;
                if *sign == b'-' { -minutes } else { minutes }
            }
            _ => return None,
        };
        let days = days(year.into(), month, day) + UNIX_DAYS as i64;
        let seconds = days * 86_400 + i64::from(hour * 3600 + minute * 60 + second) - offset_minutes * 60;
        Some(Self(u64::try_from(seconds).ok()? * SECOND + fraction))
    }
}

impl Serialize for Time {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.write())
    }
}

impl<'de> Deserialize<'de> for Time {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom("not a date and time"))
    }
}

/// The date `days` after 1970-01-01, in the Gregorian calendar.
fn civil(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month + 2) / 5 + 1) as u32;
    let month = if month < 10 { month + 3 } else { month - 9 } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

fn days(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_and_write_the_same_way() {
        for text in
            ["2026-11-11T00:00:00+00:00", "2024-02-29T23:59:59.1234567+00:00", "2000-03-01T12:30:05.5+00:00", "1970-01-01T00:00:00+00:00"]
        {
            assert_eq!(Time::parse(text).unwrap().write(), text);
        }
        assert_eq!(Time::parse("1970-01-01T00:00:00Z"), Some(Time(UNIX_DAYS * DAY)));
        assert_eq!(Time::parse("2026-11-11T02:00:00+02:00"), Time::parse("2026-11-11T00:00:00Z"));
        for text in ["", "yesterday", "2026-13-01T00:00:00Z", "2026-11-11T00:00:00X", "2026-11-11 00:00:00"] {
            assert_eq!(Time::parse(text), None, "{text}");
        }
    }

    #[test]
    fn now_is_a_sensible_date() {
        assert!(Time::now().write().as_str() > "2026");
        assert_eq!(Time(UNIX_DAYS * DAY + 15).to_system_time().duration_since(UNIX_EPOCH).unwrap().as_nanos(), 1500);
    }
}

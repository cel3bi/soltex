//! Times in the journal: ISO 8601 with up to seven decimals, as in `2026-11-13T12:00:00.5+00:00`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serializer, de};

const DAY: i64 = 86_400;

pub fn serialize<S: Serializer>(at: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format(*at))
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse(&text).ok_or_else(|| de::Error::custom("not a date and time"))
}

fn format(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (seconds, ticks) = (since.as_secs() as i64, since.subsec_nanos() / 100);
    let ((year, month, day), time) = (date(seconds / DAY), seconds % DAY);
    let decimals = if ticks == 0 { String::new() } else { format!(".{ticks:07}").trim_end_matches('0').to_owned() };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{decimals}+00:00", time / 3600, time / 60 % 60, time % 60)
}

fn parse(text: &str) -> Option<SystemTime> {
    let (day, rest) = text.split_once('T')?;
    let [year, month, day] = numbers(day, '-')?;
    let (clock, offset) = match rest.find(['Z', '+', '-']) {
        Some(at) if &rest[at..] == "Z" => (&rest[..at], 0),
        Some(at) => {
            let [hours, minutes] = numbers(&rest[at + 1..], ':')?;
            let offset = hours * 3600 + minutes * 60;
            (&rest[..at], if rest[at..].starts_with('-') { -offset } else { offset })
        }
        None => (rest, 0),
    };
    let (clock, decimals) = clock.split_once('.').unwrap_or((clock, ""));
    let [hours, minutes, seconds] = numbers(clock, ':')?;
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) || hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    if !decimals.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let nanos = decimals.bytes().chain(std::iter::repeat(b'0')).take(9).fold(0, |all, b| all * 10 + u32::from(b - b'0'));
    let total = days(year, month, day) * DAY + hours * 3600 + minutes * 60 + seconds - offset;
    // Nothing was journalled before 1970.
    UNIX_EPOCH.checked_add(Duration::new(u64::try_from(total).unwrap_or(0), nanos))
}

fn numbers<const N: usize>(text: &str, separator: char) -> Option<[i64; N]> {
    let mut parts = text.split(separator);
    let mut found = [0; N];
    for slot in &mut found {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(found)
}

/// Days since 1970-01-01 of a date, counting years from March so the leap day comes last.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The date of a day since 1970-01-01.
fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let (era, of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    (year + era * 400 + i64::from(month <= 2), month, of_year - (153 * shifted + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_known_times() {
        for (text, seconds, ticks) in [
            ("1970-01-01T00:00:00+00:00", 0, 0),
            ("2000-02-29T23:59:59+00:00", 951_868_799, 0),
            ("2026-11-13T12:00:00.5+00:00", 1_794_571_200, 5_000_000),
            ("2026-12-31T00:00:00.1234567+00:00", 1_798_675_200, 1_234_567),
        ] {
            let at = UNIX_EPOCH + Duration::new(seconds, ticks * 100);
            assert_eq!(format(at), text);
            assert_eq!(parse(text), Some(at));
        }
        for day in (0..60_000).step_by(17) {
            let (year, month, of_month) = date(day);
            assert_eq!(days(year, month, of_month), day);
        }
    }

    #[test]
    fn reads_other_offsets_and_refuses_nonsense() {
        assert_eq!(parse("2026-11-13T14:00:00+02:00"), parse("2026-11-13T12:00:00Z"));
        assert_eq!(parse("2026-11-13T07:30:00-04:30"), parse("2026-11-13T12:00:00"));
        for text in [
            "",
            "2026-11-13",
            "2026-13-01T00:00:00Z",
            "2026-11-13T25:00:00Z",
            "2026-11-13T12:00:00.x+00:00",
            "2026-11-13T12:00",
            "x-1-1T1:1:1",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}

//! How levels are written and drawn.

/// How long a microphone test listens. Every test uses this one value.
pub const TEST_SECONDS: u32 = 10;

/// "+3 dB", "−1.5 dB", "0 dB": one decimal at most, with a true minus sign.
pub fn decibels(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    let sign = if rounded > 0.0 { "+" } else { "" };
    format!("{sign}{} dB", signed(rounded, 1))
}

/// A dBFS number rounded to whole decibels with a true minus sign ("−9"), never "−0".
pub fn dbfs(value: f64) -> String {
    signed(value.round(), 0)
}

fn signed(rounded: f64, decimals: usize) -> String {
    let mut text = format!("{:.*}", decimals, rounded.abs());
    if decimals > 0 {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    if rounded < 0.0 { format!("−{text}") } else { text }
}

/// A linear peak in dBFS, never below −90 (silence).
pub fn peak_dbfs(peak: f32) -> f64 {
    if peak > 0.000_031_6 { 20.0 * f64::from(peak).log10() } else { -90.0 }
}

/// Where a linear peak sits on a bar over −60 to 0 dBFS, from 0 to 1. Unknown is empty.
pub fn meter_position(peak: Option<f32>) -> f32 {
    peak.map_or(0.0, |peak| ((peak_dbfs(peak) + 60.0) / 60.0).clamp(0.0, 1.0) as f32)
}

/// The level to draw next: up at once, down gently, so a meter can be read. `since` is the time since `shown` was drawn.
pub fn falling(shown: f32, peak: f32, since: std::time::Duration) -> f32 {
    let steps = since.as_secs_f32() / 0.1;
    peak.max(shown.max(0.0) * 0.72_f32.powf(steps)).clamp(0.0, 1.0)
}

/// A volume from 0 to 1 as "62%".
pub fn percent(volume: f32) -> String {
    format!("{:.0}%", (volume.clamp(0.0, 1.0) * 100.0).round())
}

/// A balance between two sides from −1 (all game) to 1 (all chat).
pub fn balance(value: f32) -> String {
    let amount = (value.abs() * 100.0).round();
    if amount < 1.0 { "Centered".to_owned() } else { format!("{amount:.0}% toward {}", if value < 0.0 { "Game" } else { "Chat" }) }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn numbers_use_a_true_minus_and_no_negative_zero() {
        assert_eq!(decibels(3.0), "+3 dB");
        assert_eq!(decibels(-1.46), "−1.5 dB");
        assert_eq!(decibels(-0.04), "0 dB");
        assert_eq!(decibels(20.0), "+20 dB");
        assert_eq!(dbfs(-9.4), "−9");
        assert_eq!(dbfs(-0.3), "0");
        assert_eq!(percent(0.624), "62%");
        assert_eq!(balance(-0.254), "25% toward Game");
        assert_eq!(balance(0.004), "Centered");
    }

    #[test]
    fn a_meter_rises_at_once_and_falls_the_same_at_any_frame_rate() {
        let frame = Duration::from_millis(100);
        assert_eq!(falling(0.2, 0.9, frame), 0.9);
        assert!((falling(0.5, 0.0, frame) - 0.36).abs() < 0.001);
        assert!((falling(falling(0.5, 0.0, frame / 2), 0.0, frame / 2) - 0.36).abs() < 0.001);
        assert_eq!(falling(-1.0, 0.0, frame), 0.0);
    }

    #[test]
    fn the_meter_covers_the_top_sixty_decibels() {
        assert_eq!(meter_position(Some(1.0)), 1.0);
        assert_eq!(meter_position(Some(0.0005)), 0.0);
        assert_eq!(meter_position(None), 0.0);
        assert_eq!(meter_position(Some(f32::NAN)), 0.0);
        assert!((meter_position(Some(0.1)) - 40.0 / 60.0).abs() < 0.001);
        assert_eq!(peak_dbfs(0.0), -90.0);
    }
}

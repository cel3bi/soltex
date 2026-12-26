//! What an equalizer editor needs besides drawing: its ranges, its curve and its words.

use crate::dsp::frequency_response;
use crate::error::Result;
use crate::settings::{DEFAULT_Q, DspSettings, EqBand, FilterType};

pub const MINIMUM_FREQUENCY: f64 = 20.0;
pub const MAXIMUM_FREQUENCY: f64 = 20_000.0;
/// Bands go this far up and down, in dB.
pub const GAIN_RANGE: f64 = 18.0;
pub const MINIMUM_Q: f64 = 0.1;
pub const MAXIMUM_Q: f64 = 20.0;
const POINTS: u32 = 240;
/// The rate the curve is drawn for. At the others only the last few kHz differ.
const CURVE_RATE: u32 = 48_000;

/// The equalizer's effect as (Hz, dB), evenly spread over a logarithmic scale from 20 Hz to 20 kHz. Fast enough for every
/// step of a drag.
pub fn curve(settings: &DspSettings) -> Result<Vec<(f64, f64)>> {
    let frequencies: Vec<f64> = (0..=POINTS).map(|point| MINIMUM_FREQUENCY * 1000f64.powf(f64::from(point) / f64::from(POINTS))).collect();
    let levels = frequency_response(settings, CURVE_RATE, &frequencies)?;
    Ok(frequencies.into_iter().zip(levels).collect())
}

/// Whether the shape has a level. Cuts and notches only have a frequency and a width.
pub fn has_gain(kind: FilterType) -> bool {
    matches!(kind, FilterType::Peak | FilterType::LowShelf | FilterType::HighShelf)
}

/// `band` after an edit, within the editor's ranges and rounded to values a person can read. What the edit left alone stays
/// exactly as it was.
pub fn edited(old: &EqBand, band: EqBand) -> EqBand {
    let to = |value: f64, digits: i32| (value * 10f64.powi(digits)).round() / 10f64.powi(digits);
    EqBand {
        frequency_hz: if band.frequency_hz == old.frequency_hz { band.frequency_hz } else { round_frequency(band.frequency_hz) },
        gain_db: if band.gain_db == old.gain_db { band.gain_db } else { to(band.gain_db.clamp(-GAIN_RANGE, GAIN_RANGE), 1) },
        q: if band.q == old.q || band.q == DEFAULT_Q { band.q } else { to(band.q.clamp(MINIMUM_Q, MAXIMUM_Q), 2) },
        ..band
    }
}

/// Three digits: 63.2 Hz, 1250 Hz.
pub fn round_frequency(hz: f64) -> f64 {
    let hz = hz.clamp(MINIMUM_FREQUENCY, MAXIMUM_FREQUENCY);
    let step = 10f64.powf(hz.log10().floor() - 2.0);
    (hz / step).round() * step
}

/// Flat again, at the same frequency and with the same shape.
pub fn reset(band: &EqBand) -> EqBand {
    EqBand { gain_db: 0.0, q: DEFAULT_Q, bypass: false, ..*band }
}

pub fn kind_name(kind: FilterType) -> &'static str {
    match kind {
        FilterType::Peak => "Bell",
        FilterType::LowShelf => "Low shelf",
        FilterType::HighShelf => "High shelf",
        FilterType::HighPass => "Low cut",
        FilterType::LowPass => "High cut",
        FilterType::Notch => "Notch",
    }
}

/// "80 Hz", "1.25 kHz", "12.5 kHz".
pub fn frequency_text(hz: f64) -> String {
    if hz < 1000.0 {
        return format!("{hz:.0} Hz");
    }
    let text = if hz >= 10_000.0 { format!("{:.1}", hz / 1000.0) } else { format!("{:.2}", hz / 1000.0) };
    format!("{} kHz", text.trim_end_matches('0').trim_end_matches('.'))
}

/// A band in words, for screen readers: "Band 1: Low cut, 80 Hz, Q 0.71".
pub fn describe(index: usize, band: &EqBand) -> String {
    let sign = if band.gain_db > 0.04 {
        "+"
    } else if band.gain_db < -0.04 {
        "−"
    } else {
        ""
    };
    let level = if has_gain(band.kind) { format!(", {sign}{:.1} dB", band.gain_db.abs()) } else { String::new() };
    let off = if band.bypass { ", off" } else { "" };
    format!("Band {}: {}, {}{level}, Q {:.2}{off}", index + 1, kind_name(band.kind), frequency_text(band.frequency_hz), band.q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_shows_what_the_bands_do() {
        let mut settings = DspSettings::default();
        let curve_of = |settings: &DspSettings| curve(settings).unwrap();
        let flat = curve_of(&settings);
        assert!(flat.len() == 241 && flat.iter().all(|(_, level)| level.abs() < 1e-9));
        assert!((flat[0].0 - 20.0).abs() < 1e-9 && (flat[240].0 - 20_000.0).abs() < 1e-6 && (flat[80].0 - 200.0).abs() < 1e-9);
        settings.bands[5] = EqBand::new(FilterType::Peak, 1000.0, 6.0, 1.0);
        settings.bands[0] = EqBand::new(FilterType::HighPass, 80.0, 0.0, DEFAULT_Q);
        let shaped = curve_of(&settings);
        let highest = shaped.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!((highest.0 / 1000.0 - 1.0).abs() < 0.03 && (highest.1 - 6.0).abs() < 0.05, "{highest:?}");
        assert!(shaped[0].1 < -20.0);
        settings.eq_bypass = true;
        assert!(curve_of(&settings).iter().all(|(_, level)| level.abs() < 1e-9), "bypassed is drawn as heard");
    }

    #[test]
    fn edits_are_rounded_but_leave_the_rest_alone() {
        let band = EqBand::new(FilterType::Peak, 1234.567, 1.234, DEFAULT_Q);
        let moved = edited(&band, EqBand { frequency_hz: 4321.0, ..band });
        assert!((moved.frequency_hz - 4320.0).abs() < 1e-9 && moved.gain_db == 1.234 && moved.q == DEFAULT_Q);
        let far = edited(&band, EqBand { frequency_hz: 5.0, gain_db: 40.0, q: 99.0, ..band });
        assert_eq!((far.frequency_hz, far.gain_db, far.q), (20.0, 18.0, 20.0));
        assert_eq!(edited(&band, EqBand { gain_db: -2.26, q: 1.234, ..band }).gain_db, -2.3);
        let cleared = reset(&EqBand { bypass: true, q: 3.0, ..band });
        assert_eq!(cleared, EqBand::flat(1234.567));
        assert!((round_frequency(63.24) - 63.2).abs() < 1e-9 && (round_frequency(19_999.0) - 20_000.0).abs() < 1e-6);
    }

    #[test]
    fn bands_have_plain_names() {
        for (hz, text) in
            [(80.0, "80 Hz"), (999.0, "999 Hz"), (1000.0, "1 kHz"), (1250.0, "1.25 kHz"), (12_500.0, "12.5 kHz"), (20_000.0, "20 kHz")]
        {
            assert_eq!(frequency_text(hz), text);
        }
        let band = EqBand::new(FilterType::Peak, 4000.0, -3.0, 0.9);
        assert_eq!(describe(7, &band), "Band 8: Bell, 4 kHz, −3.0 dB, Q 0.90");
        assert_eq!(
            describe(0, &EqBand { bypass: true, ..EqBand::new(FilterType::HighPass, 80.0, 2.0, DEFAULT_Q) }),
            "Band 1: Low cut, 80 Hz, Q 0.71, off"
        );
    }
}

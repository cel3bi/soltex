//! What a channel's sound processing can be set to, with the limits and defaults of saved files.

use crate::error::{Error, Result};
use crate::json::{numbered, record};
use serde::{Deserialize, Deserializer};

numbered! {
    /// The shape of an equalizer band.
    pub enum FilterType {
        Peak = 0,
        LowShelf = 1,
        HighShelf = 2,
        HighPass = 3,
        LowPass = 4,
        Notch = 5,
    }
}

pub const DEFAULT_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
pub const BAND_COUNT: usize = 10;
const CENTRES: [f64; BAND_COUNT] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];

record! {
    #[derive(Copy)]
    pub struct EqBand {
        "FrequencyHz" frequency_hz: f64 = 1000.0,
        "GainDb" gain_db: f64 = 0.0,
        "Q" q: f64 = DEFAULT_Q,
        "Type" kind: FilterType = FilterType::Peak,
        "Bypass" bypass: bool = false,
    }
}

impl EqBand {
    pub fn new(kind: FilterType, frequency_hz: f64, gain_db: f64, q: f64) -> Self {
        Self { frequency_hz, gain_db, q, kind, bypass: false }
    }

    pub fn flat(frequency_hz: f64) -> Self {
        Self { frequency_hz, ..Self::default() }
    }
}

/// Ten flat bands, an octave apart.
pub fn flat_bands() -> [EqBand; BAND_COUNT] {
    CENTRES.map(EqBand::flat)
}

record! {
    #[derive(Copy)]
    pub struct GateSettings {
        "Enabled" enabled: bool = false,
        "ThresholdDb" threshold_db: f64 = -45.0,
        "HysteresisDb" hysteresis_db: f64 = 6.0,
        "AttackMs" attack_ms: f64 = 5.0,
        "HoldMs" hold_ms: f64 = 80.0,
        "ReleaseMs" release_ms: f64 = 100.0,
        "ClosedGainDb" closed_gain_db: f64 = -80.0,
    }
}

record! {
    #[derive(Copy)]
    pub struct CompressorSettings {
        "Enabled" enabled: bool = false,
        "ThresholdDb" threshold_db: f64 = -18.0,
        "Ratio" ratio: f64 = 4.0,
        "AttackMs" attack_ms: f64 = 10.0,
        "ReleaseMs" release_ms: f64 = 120.0,
        "MakeupDb" makeup_db: f64 = 0.0,
    }
}

record! {
    /// Turns quiet passages down further, below a level the person sets. It does not tell noise from speech.
    #[derive(Copy)]
    pub struct ExpanderSettings {
        "Enabled" enabled: bool = false,
        "ThresholdDb" threshold_db: f64 = -45.0,
        "Ratio" ratio: f64 = 2.0,
        "MaximumAttenuationDb" maximum_attenuation_db: f64 = 24.0,
        "AttackMs" attack_ms: f64 = 5.0,
        "ReleaseMs" release_ms: f64 = 100.0,
    }
}

record! {
    /// Removes steady noise, frequency by frequency, below a noise level the person sets. `smooth_residual` leaves an
    /// even hiss instead of faint warbling tones.
    #[derive(Copy)]
    pub struct SuppressorSettings {
        "Enabled" enabled: bool = false,
        "NoiseFloorDb" noise_floor_db: f64 = -50.0,
        "ReductionDb" reduction_db: f64 = 18.0,
        "SmoothResidual" smooth_residual: bool = false,
    }
}

record! {
    /// Learned speech and noise separation. `maximum_reduction_db` caps how far anything is turned down; 100 is no cap.
    #[derive(Copy)]
    pub struct NeuralSettings {
        "Enabled" enabled: bool = false,
        "MaximumReductionDb" maximum_reduction_db: f64 = 100.0,
    }
}

record! {
    /// A smooth limiter at the output ceiling instead of clipping, about 1.6 ms late. `true_peak` also catches peaks
    /// between samples.
    #[derive(Copy)]
    pub struct LimiterSettings {
        "Enabled" enabled: bool = false,
        "ReleaseMs" release_ms: f64 = 80.0,
        "TruePeak" true_peak: bool = true,
    }
}

record! {
    #[derive(Copy)]
    pub struct StereoSettings {
        "Enabled" enabled: bool = false,
        "Width" width: f64 = 1.0,
        "Pan" pan: f64 = 0.0,
        "Crossfeed" crossfeed: f64 = 0.0,
        "SwapChannels" swap_channels: bool = false,
        "Mono" mono: bool = false,
    }
}

record! {
    /// Everything done to one channel's sound.
    #[derive(Copy)]
    pub struct DspSettings {
        /// `None` keeps every input; a number (from 0) uses that one hardware input for every channel.
        "InputChannel" input_channel: Option<u8> = None,
        "GainDb" gain_db: f64 = 0.0,
        "Mute" mute: bool = false,
        "GainSmoothingMs" gain_smoothing_ms: f64 = 20.0,
        "HeadroomDb" headroom_db: f64 = -6.0,
        "OutputCeiling" output_ceiling: f64 = 0.98,
        "EqBypass" eq_bypass: bool = false,
        "Bands" bands: Bands = Bands(flat_bands()),
        "Gate" gate: GateSettings = GateSettings::default(),
        "Compressor" compressor: CompressorSettings = CompressorSettings::default(),
        "NoiseAttenuation" noise_attenuation: ExpanderSettings = ExpanderSettings::default(),
        "NoiseSuppression" noise_suppression: SuppressorSettings = SuppressorSettings::default(),
        "NeuralNoiseRemoval" neural_noise_removal: NeuralSettings = NeuralSettings::default(),
        "Stereo" stereo: StereoSettings = StereoSettings::default(),
        "Limiter" limiter: LimiterSettings = LimiterSettings::default(),
    }
}

/// Exactly ten equalizer bands. A saved list that is too short is filled up with flat bands.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize)]
pub struct Bands(pub [EqBand; BAND_COUNT]);

impl<'de> Deserialize<'de> for Bands {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut bands = flat_bands();
        for (band, value) in bands.iter_mut().zip(Vec::<serde_json::Value>::deserialize(deserializer)?) {
            if let Ok(value) = serde_json::from_value(value) {
                *band = value;
            }
        }
        Ok(Self(bands))
    }
}

impl std::ops::Deref for Bands {
    type Target = [EqBand; BAND_COUNT];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Bands {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

pub const MINIMUM_RATE: u32 = 8000;
pub const MAXIMUM_RATE: u32 = 192_000;

impl DspSettings {
    /// Checks every value against its limits, for a device at `sample_rate`. Bands above what that rate can carry are
    /// fine: [`DspSettings::fitted`] moves them.
    pub fn validate(&self) -> Result<()> {
        if self.input_channel.is_some_and(|input| input > 7) {
            return Err(Error::invalid("The input channel must be between 1 and 8."));
        }
        within(self.gain_db, -80.0, 24.0, "Gain")?;
        within(self.headroom_db, -30.0, 0.0, "Headroom")?;
        within(self.gain_smoothing_ms, 1.0, 2000.0, "Gain smoothing")?;
        within(self.output_ceiling, 0.01, 1.0, "Output ceiling")?;
        for band in self.bands.iter() {
            within(band.frequency_hz, 10.0, f64::from(MAXIMUM_RATE) * 0.49, "Band frequency")?;
            within(band.gain_db, -24.0, 24.0, "Band level")?;
            within(band.q, 0.1, 20.0, "Band width (Q)")?;
        }
        within(self.limiter.release_ms, 5.0, 2000.0, "Limiter release")?;
        within(self.noise_suppression.noise_floor_db, -90.0, -20.0, "Noise floor")?;
        within(self.noise_suppression.reduction_db, 0.0, 36.0, "Noise reduction")?;
        within(self.neural_noise_removal.maximum_reduction_db, 0.0, 100.0, "Noise removal strength")?;
        within(self.stereo.width, 0.0, 2.0, "Stereo width")?;
        within(self.stereo.pan, -1.0, 1.0, "Stereo balance")?;
        within(self.stereo.crossfeed, 0.0, 1.0, "Crossfeed")?;
        within(self.gate.threshold_db, -100.0, 0.0, "Gate threshold")?;
        within(self.gate.hysteresis_db, 0.0, 24.0, "Gate hysteresis")?;
        within(self.gate.closed_gain_db, -120.0, 0.0, "Gate closed level")?;
        within(self.gate.hold_ms, 0.0, 5000.0, "Gate hold")?;
        times(self.gate.attack_ms, self.gate.release_ms, "Gate")?;
        within(self.compressor.threshold_db, -80.0, 0.0, "Compressor threshold")?;
        within(self.compressor.ratio, 1.0, 20.0, "Compressor ratio")?;
        within(self.compressor.makeup_db, 0.0, 24.0, "Compressor make-up level")?;
        times(self.compressor.attack_ms, self.compressor.release_ms, "Compressor")?;
        within(self.noise_attenuation.threshold_db, -100.0, 0.0, "Expander threshold")?;
        within(self.noise_attenuation.ratio, 1.0, 10.0, "Expander ratio")?;
        within(self.noise_attenuation.maximum_attenuation_db, 0.0, 80.0, "Expander range")?;
        times(self.noise_attenuation.attack_ms, self.noise_attenuation.release_ms, "Expander")
    }

    /// The same settings for a device at `sample_rate`, so a 16 kHz headset microphone does not refuse the default
    /// equalizer. A band above what the rate can carry either changes nothing down there and is skipped, or changes
    /// everything below it and moves to the highest place it can work.
    pub(crate) fn fitted(&self, sample_rate: u32) -> Self {
        let mut fitted = *self;
        for band in fitted.bands.iter_mut() {
            if band.frequency_hz > f64::from(sample_rate) * 0.49 {
                band.frequency_hz = f64::from(sample_rate) * 0.45;
                band.bypass |= !matches!(band.kind, FilterType::LowShelf | FilterType::HighPass);
            }
        }
        fitted
    }
}

pub(crate) fn within(value: f64, low: f64, high: f64, name: &str) -> Result<()> {
    if value.is_finite() && (low..=high).contains(&value) {
        Ok(())
    } else {
        Err(Error::invalid(format!("{name} must be between {low} and {high}.")))
    }
}

fn times(attack: f64, release: f64, name: &str) -> Result<()> {
    within(attack, 0.1, 2000.0, &format!("{name} attack"))?;
    within(release, 1.0, 5000.0, &format!("{name} release"))
}

/// Gains for the game and chat channels at a balance of -1 (game) to 1 (chat). It only ever turns one side down; the
/// middle leaves both alone.
pub fn chat_mix(balance: f64) -> Result<(f64, f64)> {
    within(balance, -1.0, 1.0, "The game and chat balance")?;
    let quieter = (balance.abs() * std::f64::consts::FRAC_PI_2).cos();
    Ok(if balance < 0.0 { (1.0, quieter) } else { (quieter, 1.0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_survive_a_round_trip() {
        let settings = DspSettings::default();
        settings.validate().unwrap();
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.starts_with(r#"{"InputChannel":null,"GainDb":0.0,"Mute":false,"GainSmoothingMs":20.0,"HeadroomDb":-6.0"#), "{text}");
        assert!(text.contains(r#""Type":0,"Bypass":false"#), "{text}");
        assert_eq!(serde_json::from_str::<DspSettings>(&text).unwrap(), settings);
    }

    #[test]
    fn files_from_other_versions_keep_what_can_be_read() {
        let text = r#"{"GainDb":-3,"Mute":"maybe","NewThing":{"a":1},"Compressor":{"Enabled":true,"Ratio":7,"Knee":2},
            "Bands":[{"FrequencyHz":80,"Type":"HighPass"},{"FrequencyHz":70,"Type":3},{"FrequencyHz":90,"GainDb":4,"Type":"Tilt"}],"Gate":null}"#;
        let settings: DspSettings = serde_json::from_str(text).unwrap();
        assert_eq!((settings.gain_db, settings.mute), (-3.0, false));
        assert_eq!((settings.compressor.enabled, settings.compressor.ratio, settings.compressor.threshold_db), (true, 7.0, -18.0));
        assert_eq!((settings.bands[0].kind, settings.bands[1].kind), (FilterType::HighPass, FilterType::HighPass));
        assert_eq!((settings.bands[2].kind, settings.bands[2].gain_db), (FilterType::Peak, 4.0));
        assert_eq!((settings.bands[9], settings.gate), (EqBand::flat(16000.0), GateSettings::default()));
        // Settings saved before noise removal and the limiter existed load with both off.
        assert!(!settings.neural_noise_removal.enabled && !settings.limiter.enabled);
    }

    #[test]
    fn values_outside_their_limits_are_refused() {
        let refused = |change: &dyn Fn(&mut DspSettings)| {
            let mut settings = DspSettings::default();
            change(&mut settings);
            settings.validate().unwrap_err().to_string()
        };
        assert_eq!(refused(&|s| s.gain_db = 24.5), "Gain must be between -80 and 24.");
        assert_eq!(refused(&|s| s.gain_db = f64::NAN), "Gain must be between -80 and 24.");
        refused(&|s| s.input_channel = Some(8));
        refused(&|s| s.headroom_db = 1.0);
        refused(&|s| s.gain_smoothing_ms = 0.0);
        refused(&|s| s.output_ceiling = 1.01);
        refused(&|s| s.bands[3].frequency_hz = 9.0);
        refused(&|s| s.bands[3].gain_db = f64::INFINITY);
        refused(&|s| s.bands[3].q = 0.0);
        refused(&|s| s.gate.hold_ms = 5001.0);
        refused(&|s| s.gate.attack_ms = 0.0);
        refused(&|s| s.compressor.ratio = 0.5);
        refused(&|s| s.compressor.release_ms = 0.5);
        refused(&|s| s.noise_attenuation.ratio = 11.0);
        refused(&|s| s.noise_suppression.noise_floor_db = -10.0);
        refused(&|s| s.noise_suppression.reduction_db = 37.0);
        refused(&|s| s.neural_noise_removal.maximum_reduction_db = 101.0);
        refused(&|s| s.stereo.width = 2.1);
        refused(&|s| s.stereo.pan = -1.1);
        refused(&|s| s.stereo.crossfeed = -0.1);
        refused(&|s| s.limiter.release_ms = 4.0);
    }

    #[test]
    fn bands_fit_a_slow_device() {
        let mut settings = DspSettings::default();
        settings.bands[8] = EqBand::new(FilterType::LowPass, 12000.0, 0.0, 1.0);
        settings.bands[7] = EqBand::new(FilterType::LowShelf, 12000.0, 3.0, 1.0);
        let fitted = settings.fitted(16000);
        assert_eq!((fitted.bands[9].frequency_hz, fitted.bands[9].bypass), (7200.0, true));
        assert_eq!((fitted.bands[8].bypass, fitted.bands[7].bypass, fitted.bands[7].frequency_hz), (true, false, 7200.0));
        assert_eq!(settings.fitted(48000), settings);
    }

    #[test]
    fn chat_mix_only_turns_down() {
        assert_eq!(chat_mix(0.0).unwrap(), (1.0, 1.0));
        let (game, chat) = chat_mix(1.0).unwrap();
        assert!(game.abs() < 1e-12 && chat == 1.0);
        let (game, chat) = chat_mix(-0.5).unwrap();
        assert!(game == 1.0 && (chat - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-12);
        assert!(chat_mix(1.1).is_err() && chat_mix(f64::NAN).is_err());
    }
}

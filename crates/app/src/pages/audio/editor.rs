//! What happens to a channel's sound. Every step is heard at once; an effect shows its controls while it is on.

use egui::{Ui, vec2};
use soltex_engine::eq;
use soltex_engine::settings::{Bands, DspSettings, EqBand, FilterType};
use soltex_ui::{Button, EqPoint, Row, Slider, checkbox, eq_editor, expander, select};

/// The strength slider's last step: everything the network calls noise goes.
const FULL_STRENGTH: f64 = 48.0;
const SLIDER: f32 = 220.0;

#[derive(Default)]
pub struct SoundEditor {
    band: Option<usize>,
    more: bool,
    /// The sound when the editor was opened, to go back to.
    before: Option<DspSettings>,
}

/// The effects that are on, named as in the editor.
pub fn summary(sound: &DspSettings) -> String {
    let shapes = |band: &EqBand| !band.bypass && (band.gain_db.abs() >= 0.05 || !eq::has_gain(band.kind));
    let steps = [
        (sound.neural_noise_removal.enabled, "AI noise removal"),
        (!sound.eq_bypass && sound.bands.iter().any(shapes), "Equalizer"),
        (sound.gate.enabled, "Noise gate"),
        (sound.compressor.enabled, "Compressor"),
        (sound.stereo.enabled, "Stereo"),
        (sound.noise_suppression.enabled, "Steady noise"),
        (sound.noise_attenuation.enabled, "Quiet parts"),
        (sound.limiter.enabled, "Safety limiter"),
    ];
    let mut on: Vec<String> = steps.into_iter().filter(|(on, _)| *on).map(|(_, name)| name.to_owned()).collect();
    if sound.gain_db.abs() >= 0.05 {
        on.insert(0, format!("Level {}", db(sound.gain_db)));
    }
    if on.is_empty() { "Nothing is changed yet.".to_owned() } else { on.join(", ") }
}

fn db(value: f64) -> String {
    soltex_audio::levels::decibels(value)
}

/// A row with a slider. Values nobody touches stay exactly as they were saved.
fn slide(
    ui: &mut Ui,
    row: Row<'_>,
    name: &str,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    reading: impl Fn(f64) -> String,
) {
    let mut shown = (*value).clamp(*range.start(), *range.end()) as f32;
    let range = *range.start() as f32..=*range.end() as f32;
    let slider = Slider::new(name, range).step(step as f32).width(SLIDER).reading(|value| reading(f64::from(value)));
    if row.show(ui, |ui| slider.show(ui, &mut shown)).changed() {
        *value = (f64::from(shown) * 1000.0).round() / 1000.0;
    }
}

fn child(title: &str) -> Row<'_> {
    Row::new(title).child()
}

impl SoundEditor {
    /// Forgets which sound it was opened with.
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Draws the controls for `now`. Returns the sound after an edit. `voice` is the microphone.
    pub fn ui(&mut self, ui: &mut Ui, voice: bool, now: &DspSettings) -> Option<DspSettings> {
        let before = *self.before.get_or_insert(*now);
        let mut next = *now;
        let sound = &mut next;

        let level = Row::new("Level").hint("Before anything else. Raise it for a quiet source.");
        slide(ui, level, "Level", &mut sound.gain_db, -24.0..=24.0, 0.5, db);

        let hint = if voice {
            "Takes out what isn't your voice: keyboards, mouse clicks, fans, traffic. Adds about 30 ms."
        } else {
            "Takes out what isn't a voice. For chat only: it would strip music and games. Adds about 30 ms."
        };
        let neural = &mut sound.neural_noise_removal;
        Row::new("AI noise removal").hint(hint).switch(ui, &mut neural.enabled);
        if neural.enabled {
            let mut strength = neural.maximum_reduction_db.min(FULL_STRENGTH);
            let shown = strength;
            let words = |value: f64| if value >= FULL_STRENGTH { "Full".to_owned() } else { format!("{value:.0} dB") };
            let row = child("Strength").anchor("noise strength").hint("Lower keeps a little of the room, which sounds more natural.");
            slide(ui, row, "Noise removal strength", &mut strength, 6.0..=FULL_STRENGTH, 1.0, words);
            if strength != shown {
                neural.maximum_reduction_db = if strength >= FULL_STRENGTH { 100.0 } else { strength };
            }
        }

        let mut on = !sound.eq_bypass;
        Row::new("Equalizer").hint("Shapes the tone.").switch(ui, &mut on);
        sound.eq_bypass = !on;
        if on {
            ui.add_space(10.0);
            self.equalizer(ui, &mut sound.bands);
        }

        let gate = Row::new("Noise gate").hint("Closes between words, so breathing and keyboard noise drop away.");
        gate.switch(ui, &mut sound.gate.enabled);
        if sound.gate.enabled {
            let row = child("Opens above").anchor("gate").hint("Too high cuts off quiet syllables.");
            slide(ui, row, "Gate opens above", &mut sound.gate.threshold_db, -90.0..=-10.0, 1.0, db);
        }

        let compressor = &mut sound.compressor;
        let hint = if voice { "Evens out loud and quiet words." } else { "Evens out loud and quiet parts." };
        Row::new("Compressor").hint(hint).switch(ui, &mut compressor.enabled);
        if compressor.enabled {
            slide(ui, child("Starts at"), "Compressor starts at", &mut compressor.threshold_db, -60.0..=0.0, 1.0, db);
            slide(ui, child("Strength").anchor("ratio"), "Compressor strength", &mut compressor.ratio, 1.0..=20.0, 0.5, |v| {
                format!("{v} : 1")
            });
            slide(ui, child("Make up volume"), "Compressor make-up volume", &mut compressor.makeup_db, 0.0..=24.0, 0.5, db);
        }

        if !voice {
            stereo(ui, sound);
        }
        ui.add_space(2.0);
        let mut open = self.more;
        expander(ui, "More", "Simple noise reduction and the limit on loudness.", &mut open, |_| {}, |ui| more(ui, sound));
        self.more = open;

        ui.add_space(14.0);
        if Button::new("Undo my changes").enabled(*now != before).show(ui).clicked() {
            next = before;
        }
        (next != *now).then_some(next)
    }

    fn equalizer(&mut self, ui: &mut Ui, bands: &mut Bands) {
        // The first band that does something says what this sound is about.
        let works = |band: &EqBand| !band.bypass && (band.gain_db.abs() > 0.04 || !eq::has_gain(band.kind));
        let mut selected = *self.band.get_or_insert_with(|| bands.iter().position(works).unwrap_or(0));
        let point = |band: &EqBand| EqPoint {
            hz: band.frequency_hz as f32,
            db: eq::has_gain(band.kind).then_some(band.gain_db as f32),
            q: band.q as f32,
            on: !band.bypass,
        };
        let before = bands.map(|band| point(&band));
        let mut points = before;
        let line = |bands: Bands| -> Vec<(f32, f32)> {
            let sound = DspSettings { bands, ..DspSettings::default() };
            eq::curve(&sound).unwrap_or_default().into_iter().map(|(hz, db)| (hz as f32, db as f32)).collect()
        };
        let mut alone = Bands(bands.map(|band| EqBand { bypass: true, ..band }));
        alone[selected] = bands[selected];
        eq_editor(ui, "Equalizer curve", &mut points, &mut selected, &line(*bands), &line(alone));
        for ((band, point), was) in bands.iter_mut().zip(points).zip(before) {
            if point == was {
                continue;
            }
            let next = EqBand {
                frequency_hz: if point.hz == was.hz { band.frequency_hz } else { f64::from(point.hz) },
                gain_db: if point.db == was.db { band.gain_db } else { point.db.map_or(band.gain_db, f64::from) },
                q: if point.q == was.q { band.q } else { f64::from(point.q) },
                bypass: !point.on,
                ..*band
            };
            *band = eq::edited(band, next);
        }
        self.band = Some(selected);

        ui.add_space(8.0);
        let band = &mut bands[selected];
        let mut flatten = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            let choices: Vec<_> = (0..points.len()).map(|index| (index, format!("Band {}", index + 1))).collect();
            if select(ui, "Band", &mut selected, &choices, 104.0).changed() {
                self.band = Some(selected);
            }
            let shapes = FilterType::ALL.map(|kind| (kind, eq::kind_name(kind).to_owned()));
            select(ui, "Shape", &mut band.kind, &shapes, 124.0);
            let mut on = !band.bypass;
            if checkbox(ui, &mut on, "On").changed() {
                band.bypass = !on;
            }
            if Button::new("Reset band").show(ui).clicked() {
                *band = eq::reset(band);
            }
            flatten = Button::new("Make flat").tip("Every band back to no change. Frequencies and shapes stay.").show(ui).clicked();
        });
        let old = *band;
        let mut octave = band.frequency_hz.clamp(eq::MINIMUM_FREQUENCY, eq::MAXIMUM_FREQUENCY).log2();
        let shown = octave;
        let whole = eq::MINIMUM_FREQUENCY.log2()..=eq::MAXIMUM_FREQUENCY.log2();
        slide(ui, child("Frequency"), "Band frequency", &mut octave, whole, 1.0 / 12.0, |octave| {
            eq::frequency_text(eq::round_frequency(octave.exp2()))
        });
        if octave != shown {
            band.frequency_hz = octave.exp2();
        }
        if eq::has_gain(band.kind) {
            let range = -eq::GAIN_RANGE..=eq::GAIN_RANGE;
            slide(ui, child("Level").anchor("band level"), "Band level", &mut band.gain_db, range, 0.5, db);
        }
        let mut width = band.q.clamp(eq::MINIMUM_Q, eq::MAXIMUM_Q).log2();
        let shown = width;
        let row = child("Width (Q)").hint("Higher is narrower.");
        let range = eq::MINIMUM_Q.log2()..=eq::MAXIMUM_Q.log2();
        slide(ui, row, "Band width", &mut width, range, 0.1, |width| format!("{:.2}", width.exp2()));
        if width != shown {
            band.q = width.exp2();
        }
        *band = eq::edited(&old, *band);
        if flatten {
            bands.iter_mut().for_each(|band| band.gain_db = 0.0);
        }
    }
}

fn stereo(ui: &mut Ui, sound: &mut DspSettings) {
    let stereo = &mut sound.stereo;
    Row::new("Stereo").hint("Width, balance and headphone crossfeed.").switch(ui, &mut stereo.enabled);
    if !stereo.enabled {
        return;
    }
    let percent = |value: f64| format!("{:.0}%", value * 100.0);
    slide(ui, child("Width"), "Stereo width", &mut stereo.width, 0.0..=2.0, 0.05, percent);
    slide(ui, child("Balance"), "Left and right balance", &mut stereo.pan, -1.0..=1.0, 0.05, |value| match (value * 100.0).round() {
        0.0 => "Center".to_owned(),
        left if left < 0.0 => format!("L {:.0}", -left),
        right => format!("R {right:.0}"),
    });
    let row = child("Crossfeed").hint("Lets each ear hear a little of the other side, as with speakers.");
    slide(ui, row, "Crossfeed", &mut stereo.crossfeed, 0.0..=1.0, 0.05, percent);
    child("Mono").switch(ui, &mut stereo.mono);
    child("Swap left and right").switch(ui, &mut stereo.swap_channels);
}

fn more(ui: &mut Ui, sound: &mut DspSettings) {
    let suppression = &mut sound.noise_suppression;
    let row = Row::new("Steady noise").hint("Lowers fans and hum below a noise level you set. Lighter than AI noise removal.");
    row.switch(ui, &mut suppression.enabled);
    if suppression.enabled {
        slide(ui, child("Strength").anchor("steady"), "Steady noise strength", &mut suppression.reduction_db, 0.0..=36.0, 1.0, db);
        slide(ui, child("Noise level"), "Steady noise level", &mut suppression.noise_floor_db, -90.0..=-20.0, 1.0, db);
        child("Smooth background").switch(ui, &mut suppression.smooth_residual);
    }
    let quiet = &mut sound.noise_attenuation;
    Row::new("Quiet parts")
        .hint("Turns down what is quieter than a level you set, more gently than a gate.")
        .switch(ui, &mut quiet.enabled);
    if quiet.enabled {
        slide(ui, child("Below"), "Quiet parts below", &mut quiet.threshold_db, -90.0..=-10.0, 1.0, db);
        slide(ui, child("At most"), "Quiet parts at most", &mut quiet.maximum_attenuation_db, 0.0..=60.0, 1.0, |value| db(-value));
    }
    Row::new("Safety limiter").hint("Turns loud peaks down instead of clipping them. Adds 1.6 ms.").switch(ui, &mut sound.limiter.enabled);
    let mut ceiling = 20.0 * sound.output_ceiling.clamp(0.01, 1.0).log10();
    let shown = ceiling;
    let row = Row::new("Never louder than").last();
    slide(ui, row, "Never louder than", &mut ceiling, -12.0..=0.0, 0.1, db);
    if ceiling != shown {
        sound.output_ceiling = (10_f64.powf(ceiling / 20.0) * 10_000.0).round() / 10_000.0;
    }
}

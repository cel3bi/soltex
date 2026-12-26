//! Pitch analysis of the last 36 ms, at half and then full resolution.

pub(super) const MIN_PERIOD: usize = 60;
pub(super) const MAX_PERIOD: usize = 768;
pub(super) const WINDOW: usize = 960;
/// Samples of history the analysis needs.
pub(super) const HISTORY: usize = MAX_PERIOD + WINDOW;
pub(super) const HALF: usize = HISTORY / 2;

#[inline(always)]
fn inner(x: &[f32], y: &[f32]) -> f32 {
    x.iter().zip(y).fold(0.0, |sum, (a, b)| sum + a * b)
}

/// `output[lag]` = the sum of x[j] * y[j + lag]. Eight lags at a time, each summed in order, so the result does not
/// depend on the width.
#[inline(always)]
fn correlate(x: &[f32], y: &[f32], output: &mut [f32]) {
    let mut lag = 0;
    while lag + 8 <= output.len() {
        let mut sum = [0.0f32; 8];
        for (&a, window) in x.iter().zip(y[lag..].windows(8)) {
            for (total, &b) in sum.iter_mut().zip(window) {
                *total += a * b;
            }
        }
        output[lag..lag + 8].copy_from_slice(&sum);
        lag += 8;
    }
    for lag in lag..output.len() {
        output[lag] = inner(x, &y[lag..lag + x.len()]);
    }
}

/// Halves the rate and flattens the spectrum, so formants do not pass for the pitch.
#[inline(always)]
pub(super) fn downsample(history: &[f32; HISTORY], output: &mut [f32; HALF]) {
    output[0] = 0.5 * (0.5 * history[1] + history[0]);
    for i in 1..HALF {
        output[i] = 0.5 * (0.5 * (history[2 * i - 1] + history[2 * i + 1]) + history[2 * i]);
    }

    let mut ac = [0.0f32; 5];
    let fast = HALF - 4;
    for (lag, value) in ac.iter_mut().enumerate() {
        *value = inner(&output[..fast], &output[lag..lag + fast]);
        let tail = (lag + fast..HALF).fold(0.0f32, |sum, i| sum + output[i] * output[i - lag]);
        *value += tail;
    }
    ac[0] *= 1.0001;
    for (i, value) in ac.iter_mut().enumerate().skip(1) {
        *value -= *value * (0.008 * i as f32) * (0.008 * i as f32);
    }

    let mut lpc = predictor(&ac);
    let mut fade = 1.0f32;
    for value in &mut lpc {
        fade *= 0.9;
        *value *= fade;
    }
    let taps = [lpc[0] + 0.8, lpc[1] + 0.8 * lpc[0], lpc[2] + 0.8 * lpc[1], lpc[3] + 0.8 * lpc[2], 0.8 * lpc[3]];
    let mut past = [0.0f32; 5];
    for value in output.iter_mut() {
        let current = *value;
        let mut sum = current;
        for (tap, old) in taps.iter().zip(&past) {
            sum += tap * old;
        }
        past = [current, past[0], past[1], past[2], past[3]];
        *value = sum;
    }
}

/// Fourth-order linear prediction from the autocorrelation (Levinson-Durbin).
#[inline(always)]
fn predictor(ac: &[f32; 5]) -> [f32; 4] {
    let mut lpc = [0.0f32; 4];
    let mut error = ac[0];
    if ac[0] == 0.0 {
        return lpc;
    }
    for i in 0..4 {
        let mut sum = 0.0f32;
        for j in 0..i {
            sum += lpc[j] * ac[i - j];
        }
        sum += ac[i + 1];
        let r = -sum / error;
        lpc[i] = r;
        for j in 0..(i + 1) >> 1 {
            let (a, b) = (lpc[j], lpc[i - 1 - j]);
            lpc[j] = a + r * b;
            lpc[i - 1 - j] = b + r * a;
        }
        error -= (r * r) * error;
        if error < 0.001 * ac[0] {
            break;
        }
    }
    lpc
}

#[inline(always)]
fn best_two(correlation: &[f32], y: &[f32], length: usize) -> [usize; 2] {
    let mut energy = y[..length].iter().fold(1.0f32, |sum, value| sum + value * value);
    let (mut score, mut weight, mut best) = ([-1.0f32; 2], [0.0f32; 2], [0usize, 1]);
    for (i, &value) in correlation.iter().enumerate() {
        if value > 0.0 {
            // Scaled so that squaring neither overflows nor underflows.
            let value = value * 1e-12;
            let square = value * value;
            if square * weight[1] > score[1] * energy {
                if square * weight[0] > score[0] * energy {
                    (score[1], weight[1], best[1]) = (score[0], weight[0], best[0]);
                    (score[0], weight[0], best[0]) = (square, energy, i);
                } else {
                    (score[1], weight[1], best[1]) = (square, energy, i);
                }
            }
        }
        energy += y[i + length] * y[i + length] - y[i] * y[i];
        energy = if 1.0 > energy { 1.0 } else { energy };
    }
    best
}

/// The most likely lag, counted back from `MAX_PERIOD`.
#[inline(always)]
pub(super) fn search(y: &[f32; HALF]) -> usize {
    const LAGS: usize = MAX_PERIOD - 3 * MIN_PERIOD;
    let x = &y[MAX_PERIOD / 2..];
    let mut x4 = [0.0f32; WINDOW / 4];
    let mut y4 = [0.0f32; (WINDOW + LAGS) / 4];
    for (j, value) in x4.iter_mut().enumerate() {
        *value = x[2 * j];
    }
    for (j, value) in y4.iter_mut().enumerate() {
        *value = y[2 * j];
    }

    let mut correlation = [0.0f32; LAGS / 2];
    correlate(&x4, &y4, &mut correlation[..LAGS / 4]);
    let coarse = best_two(&correlation[..LAGS / 4], &y4, WINDOW / 4);

    for (i, value) in correlation.iter_mut().enumerate() {
        *value = 0.0;
        if i.abs_diff(2 * coarse[0]) > 2 && i.abs_diff(2 * coarse[1]) > 2 {
            continue;
        }
        let sum = inner(&x[..WINDOW / 2], &y[i..i + WINDOW / 2]);
        *value = if -1.0 > sum { -1.0 } else { sum };
    }
    let best = best_two(&correlation, y, WINDOW / 2)[0];
    if best > 0 && best < LAGS / 2 - 1 {
        let (a, b, c) = (correlation[best - 1], correlation[best], correlation[best + 1]);
        if c - a > 0.7 * (b - a) {
            return 2 * best - 1;
        }
        if a - c > 0.7 * (b - c) {
            return 2 * best + 1;
        }
    }
    2 * best
}

#[inline(always)]
fn gain(xy: f32, xx: f32, yy: f32) -> f32 {
    (f64::from(xy) / f64::from(1.0 + xx * yy).sqrt()) as f32
}

/// Replaces a multiple of the true period by the period itself. Returns the period and how periodic the signal is.
#[inline(always)]
pub(super) fn remove_doubling(buffer: &[f32; HALF], period: usize, previous: usize, previous_gain: f32) -> (usize, f32) {
    const SECOND: [usize; 16] = [0, 0, 3, 2, 3, 2, 5, 2, 3, 2, 3, 2, 5, 2, 3, 2];
    const LONGEST: usize = MAX_PERIOD / 2;
    const SHORTEST: usize = MIN_PERIOD / 2;
    const N: usize = WINDOW / 2;
    let x = &buffer[LONGEST..LONGEST + N];
    let delayed = |lag: usize| &buffer[LONGEST - lag..LONGEST - lag + N];
    let previous = previous / 2;
    let start = (period / 2).min(LONGEST - 1);

    let xx = inner(x, x);
    let xy = inner(x, delayed(start));
    let mut energies = [0.0f32; LONGEST + 1];
    energies[0] = xx;
    let mut running = xx;
    for (i, energy) in energies.iter_mut().enumerate().skip(1) {
        let (entering, leaving) = (buffer[LONGEST - i], buffer[LONGEST + N - i]);
        running = running + entering * entering - leaving * leaving;
        *energy = if 0.0 > running { 0.0 } else { running };
    }

    let (mut best_xy, mut best_yy, mut best) = (xy, energies[start], start);
    let first = gain(xy, xx, best_yy);
    let mut strength = first;
    for (k, second) in SECOND.into_iter().enumerate().skip(2) {
        let shorter = (2 * start + k) / (2 * k);
        if shorter < SHORTEST {
            break;
        }
        let other =
            if k == 2 { if shorter + start > LONGEST { start } else { start + shorter } } else { (2 * second * start + k) / (2 * k) };
        let xy = 0.5 * (inner(x, delayed(shorter)) + inner(x, delayed(other)));
        let yy = 0.5 * (energies[shorter] + energies[other]);
        let candidate = gain(xy, xx, yy);
        let distance = shorter.abs_diff(previous);
        let steady = if distance <= 1 {
            previous_gain
        } else if distance <= 2 && 5 * k * k < start {
            0.5 * previous_gain
        } else {
            0.0
        };
        let at_least = |floor: f32, share: f32| {
            let threshold = share * first - steady;
            if floor > threshold { floor } else { threshold }
        };
        // Very short periods need more proof: short-term correlation looks like them.
        let threshold = if shorter < 3 * SHORTEST { at_least(0.4, 0.85) } else { at_least(0.3, 0.7) };
        if candidate > threshold {
            (best_xy, best_yy, best, strength) = (xy, yy, shorter, candidate);
        }
    }
    best_xy = if 0.0 > best_xy { 0.0 } else { best_xy };
    let mut confidence = if best_yy <= best_xy { 1.0 } else { best_xy / (best_yy + 1.0) };
    let [before, at, after] = [best - 1, best, best + 1].map(|lag| inner(x, delayed(lag)));
    let refined = if after - before > 0.7 * (at - before) {
        2 * best + 1
    } else if before - after > 0.7 * (at - after) {
        2 * best - 1
    } else {
        2 * best
    };
    if confidence > strength {
        confidence = strength;
    }
    (refined.max(MIN_PERIOD), confidence)
}

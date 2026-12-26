//! The network's arithmetic. The same source is compiled twice, for any x64 CPU and for AVX2; only the integer matrix
//! product is written out for AVX2. Nothing here fuses or reorders floating-point steps, so both give the same bits.

use super::model::{FloatLayer, IntegerLayer, NEURONS};

/// Which instruction set the network runs on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kernel {
    Portable,
    Avx2,
    #[cfg(test)]
    Reference,
}

impl Kernel {
    /// The fastest one this CPU has.
    pub fn best() -> Self {
        if std::is_x86_feature_detected!("avx2") { Self::Avx2 } else { Self::Portable }
    }
}

/// The parts that may differ between instruction sets.
pub(super) trait Arithmetic {
    #[inline(always)]
    fn quantize(input: &[f32; NEURONS], output: &mut [u8; NEURONS]) {
        for (out, value) in output.iter_mut().zip(input) {
            // Inputs are activations in -1..=1. The cast saturates, as the packed conversion does.
            *out = (value * 127.0 + 127.0).round_ties_even() as u8;
        }
    }

    #[inline(always)]
    fn float_product<const N: usize>(layer: &FloatLayer, input: &[f32], output: &mut [f32; N]) {
        debug_assert_eq!(layer.weights.len(), N * input.len());
        let mut sum = [0.0f32; N];
        for (value, column) in input.iter().zip(layer.weights.as_chunks::<N>().0) {
            for (total, weight) in sum.iter_mut().zip(column) {
                *total += weight * value;
            }
        }
        *output = sum;
    }

    fn integer_product(layer: &IntegerLayer, input: &[u8; NEURONS], output: &mut [f32]);

    #[inline(always)]
    fn add_diagonal(diagonal: &[f32], input: &[f32; NEURONS], output: &mut [f32]) {
        for (part, weights) in output.as_chunks_mut::<NEURONS>().0.iter_mut().zip(diagonal.as_chunks::<NEURONS>().0) {
            for ((out, weight), value) in part.iter_mut().zip(weights).zip(input) {
                *out += weight * value;
            }
        }
    }

    #[inline(always)]
    fn tanh(values: &mut [f32]) {
        for value in values {
            let square = *value * *value;
            let above = (0.608_630_4 * square + 96.392_36) * square + 952.528;
            let below = (11.886_009 * square + 413.368) * square + 952.724;
            *value = limit(above * *value / below, -1.0);
        }
    }

    #[inline(always)]
    fn sigmoid(values: &mut [f32]) {
        for value in values {
            let square = *value * *value;
            let above = (0.009_509_85 * square + 6.024_522_3) * square + 238.132;
            let below = (0.742_875_6 * square + 103.342) * square + 952.724;
            *value = limit(above * *value / below + 0.5, 0.0);
        }
    }
}

#[inline(always)]
fn limit(value: f32, lowest: f32) -> f32 {
    let value = if value > 1.0 { 1.0 } else { value };
    if value < lowest { lowest } else { value }
}

pub(super) struct Portable;

impl Arithmetic for Portable {
    #[inline(always)]
    fn integer_product(layer: &IntegerLayer, input: &[u8; NEURONS], output: &mut [f32]) {
        let mut blocks = layer.blocks.iter();
        let mut weights = layer.weights.as_chunks::<32>().0.iter();
        for (out, scale) in output.as_chunks_mut::<8>().0.iter_mut().zip(layer.scale.as_chunks::<8>().0) {
            let mut sum = [0i32; 8];
            let count = blocks.next().map_or(0, |&count| usize::from(count));
            for (&at, block) in blocks.by_ref().take(count).zip(weights.by_ref()) {
                let at = usize::from(at);
                let part: [i16; 4] = std::array::from_fn(|i| i16::from(input[at + i]));
                for (total, row) in sum.iter_mut().zip(block.as_chunks::<4>().0) {
                    let products: [i32; 4] = std::array::from_fn(|i| i32::from(part[i]) * i32::from(i16::from(row[i])));
                    *total += products[0] + products[1] + products[2] + products[3];
                }
            }
            for ((value, total), scale) in out.iter_mut().zip(sum).zip(scale) {
                *value = total as f32 * scale;
            }
        }
    }
}

pub(super) struct Avx2;

impl Arithmetic for Avx2 {
    #[inline(always)]
    fn integer_product(layer: &IntegerLayer, input: &[u8; NEURONS], output: &mut [f32]) {
        // SAFETY: `Avx2` is only used from functions compiled for, and called on, CPUs with AVX2 (see `Denoiser`).
        unsafe { integer_product_avx2(layer, input, output) }
    }
}

/// # Safety
/// The CPU must have AVX2. The layer must have passed the checks in `Reader::integer_layer`.
#[target_feature(enable = "avx2")]
unsafe fn integer_product_avx2(layer: &IntegerLayer, input: &[u8; NEURONS], output: &mut [f32]) {
    use std::arch::x86_64::*;
    assert!(output.len() == layer.scale.len() && layer.inputs == NEURONS);
    let ones = _mm256_set1_epi16(1);
    let mut block = layer.blocks.as_ptr();
    let mut weights = layer.weights.as_ptr();
    for (out, scale) in output.as_chunks_mut::<8>().0.iter_mut().zip(layer.scale.as_chunks::<8>().0) {
        // SAFETY: when the model was loaded, the block counts were checked to add up to exactly the stored lists and
        // weights, and every input position to leave room for four values.
        unsafe {
            let mut sum = _mm256_setzero_si256();
            let count = *block;
            block = block.add(1);
            for _ in 0..count {
                let four = input.as_ptr().add(usize::from(*block)).cast::<i32>().read_unaligned();
                block = block.add(1);
                let pairs = _mm256_maddubs_epi16(_mm256_set1_epi32(four), _mm256_loadu_si256(weights.cast()));
                weights = weights.add(32);
                sum = _mm256_add_epi32(sum, _mm256_madd_epi16(pairs, ones));
            }
            _mm256_storeu_ps(out.as_mut_ptr(), _mm256_mul_ps(_mm256_cvtepi32_ps(sum), _mm256_loadu_ps(scale.as_ptr())));
        }
    }
}

/// The arithmetic of the C library's AVX2 build, with its fused steps and approximate reciprocal. It exists to show that
/// everything else matches that library to the bit.
#[cfg(test)]
pub(super) struct Reference;

#[cfg(test)]
impl Arithmetic for Reference {
    fn quantize(input: &[f32; NEURONS], output: &mut [u8; NEURONS]) {
        for (out, value) in output.iter_mut().zip(input) {
            *out = value.mul_add(127.0, 127.0).round_ties_even() as u8;
        }
    }

    fn float_product<const N: usize>(layer: &FloatLayer, input: &[f32], output: &mut [f32; N]) {
        let mut sum = [0.0f32; N];
        for (value, column) in input.iter().zip(layer.weights.as_chunks::<N>().0) {
            for (total, weight) in sum.iter_mut().zip(column) {
                *total = weight.mul_add(*value, *total);
            }
        }
        *output = sum;
    }

    fn integer_product(layer: &IntegerLayer, input: &[u8; NEURONS], output: &mut [f32]) {
        Portable::integer_product(layer, input, output);
    }

    fn add_diagonal(diagonal: &[f32], input: &[f32; NEURONS], output: &mut [f32]) {
        for (part, weights) in output.as_chunks_mut::<NEURONS>().0.iter_mut().zip(diagonal.as_chunks::<NEURONS>().0) {
            for ((out, weight), value) in part.iter_mut().zip(weights).zip(input) {
                *out = weight.mul_add(*value, *out);
            }
        }
    }

    fn tanh(values: &mut [f32]) {
        for value in values {
            let square = *value * *value;
            let above = 0.608_630_4f32.mul_add(square, 96.392_36).mul_add(square, 952.528);
            let below = 11.886_009f32.mul_add(square, 413.368).mul_add(square, 952.724);
            *value = limit(above * *value * reciprocal(below), -1.0);
        }
    }

    fn sigmoid(values: &mut [f32]) {
        for value in values {
            let square = *value * *value;
            let above = 0.009_509_85f32.mul_add(square, 6.024_522_3).mul_add(square, 238.132);
            let below = 0.742_875_6f32.mul_add(square, 103.342).mul_add(square, 952.724);
            *value = limit((above * *value).mul_add(reciprocal(below), 0.5), 0.0);
        }
    }
}

#[cfg(test)]
fn reciprocal(value: f32) -> f32 {
    use std::arch::x86_64::{_mm_cvtss_f32, _mm_rcp_ps, _mm_set1_ps};
    // SAFETY: SSE is part of x64.
    unsafe { _mm_cvtss_f32(_mm_rcp_ps(_mm_set1_ps(value))) }
}

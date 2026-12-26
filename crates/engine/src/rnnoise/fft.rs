use super::model::Model;

pub(super) const SIZE: usize = 960;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
#[repr(C)]
pub(super) struct Complex {
    pub re: f32,
    pub im: f32,
}

impl Complex {
    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        Self { re: self.re + other.re, im: self.im + other.im }
    }

    #[inline(always)]
    fn minus(self, other: Self) -> Self {
        Self { re: self.re - other.re, im: self.im - other.im }
    }

    #[inline(always)]
    fn turned(self, by: [f32; 2]) -> Self {
        Self { re: self.re * by[0] - self.im * by[1], im: self.re * by[1] + self.im * by[0] }
    }

    #[inline(always)]
    fn scaled(self, by: f32) -> Self {
        Self { re: self.re * by, im: self.im * by }
    }
}

/// Forward transform of 960 values (5 x 3 x 4 x 4 x 4), scaled by 1/960. `input` gives the value at an index.
#[inline(always)]
pub(super) fn forward(model: &Model, output: &mut [Complex; SIZE], input: impl Fn(usize) -> Complex) {
    let scale = 0.0010416667f32;
    for (at, &target) in model.order.iter().enumerate() {
        output[usize::from(target)] = input(at).scaled(scale);
    }
    first_fours(output);
    fours::<4>(output, &model.twiddles, 60);
    fours::<16>(output, &model.twiddles, 15);
    threes(output, &model.twiddles);
    fives(output, &model.twiddles);
}

#[inline(always)]
fn first_fours(values: &mut [Complex; SIZE]) {
    for group in values.as_chunks_mut::<4>().0 {
        let [a, b, c, d] = *group;
        let low = a.minus(c);
        let sum = a.plus(c);
        let odd = b.plus(d);
        let turn = b.minus(d);
        group[2] = sum.minus(odd);
        group[0] = sum.plus(odd);
        group[1] = Complex { re: low.re + turn.im, im: low.im - turn.re };
        group[3] = Complex { re: low.re - turn.im, im: low.im + turn.re };
    }
}

#[inline(always)]
fn fours<const M: usize>(values: &mut [Complex; SIZE], twiddles: &[[f32; 2]], stride: usize) {
    for group in values.chunks_exact_mut(4 * M) {
        let (first, rest) = group.split_at_mut(M);
        let (second, rest) = rest.split_at_mut(M);
        let (third, fourth) = rest.split_at_mut(M);
        for j in 0..M {
            let s0 = second[j].turned(twiddles[j * stride]);
            let s1 = third[j].turned(twiddles[2 * j * stride]);
            let s2 = fourth[j].turned(twiddles[3 * j * stride]);
            let s5 = first[j].minus(s1);
            let sum = first[j].plus(s1);
            let s3 = s0.plus(s2);
            let s4 = s0.minus(s2);
            third[j] = sum.minus(s3);
            first[j] = sum.plus(s3);
            second[j] = Complex { re: s5.re + s4.im, im: s5.im - s4.re };
            fourth[j] = Complex { re: s5.re - s4.im, im: s5.im + s4.re };
        }
    }
}

#[inline(always)]
fn threes(values: &mut [Complex; SIZE], twiddles: &[[f32; 2]]) {
    const M: usize = 64;
    let turn = twiddles[5 * M][1];
    for group in values.as_chunks_mut::<{ 3 * M }>().0 {
        let (first, rest) = group.split_at_mut(M);
        let (second, third) = rest.split_at_mut(M);
        for j in 0..M {
            let s1 = second[j].turned(twiddles[5 * j]);
            let s2 = third[j].turned(twiddles[10 * j]);
            let s3 = s1.plus(s2);
            let s0 = s1.minus(s2).scaled(turn);
            let middle = Complex { re: first[j].re - s3.re * 0.5, im: first[j].im - s3.im * 0.5 };
            first[j] = first[j].plus(s3);
            third[j] = Complex { re: middle.re + s0.im, im: middle.im - s0.re };
            second[j] = Complex { re: middle.re - s0.im, im: middle.im + s0.re };
        }
    }
}

#[inline(always)]
fn fives(values: &mut [Complex; SIZE], twiddles: &[[f32; 2]]) {
    const M: usize = 192;
    let [ya, yb] = [twiddles[M], twiddles[2 * M]];
    let (f0, rest) = values.split_at_mut(M);
    let (f1, rest) = rest.split_at_mut(M);
    let (f2, rest) = rest.split_at_mut(M);
    let (f3, f4) = rest.split_at_mut(M);
    for u in 0..M {
        let s0 = f0[u];
        let s1 = f1[u].turned(twiddles[u]);
        let s2 = f2[u].turned(twiddles[2 * u]);
        let s3 = f3[u].turned(twiddles[3 * u]);
        let s4 = f4[u].turned(twiddles[4 * u]);
        let (s7, s10) = (s1.plus(s4), s1.minus(s4));
        let (s8, s9) = (s2.plus(s3), s2.minus(s3));
        f0[u] = Complex { re: s0.re + (s7.re + s8.re), im: s0.im + (s7.im + s8.im) };
        let s5 = Complex { re: s0.re + (s7.re * ya[0] + s8.re * yb[0]), im: s0.im + (s7.im * ya[0] + s8.im * yb[0]) };
        let s6 = Complex { re: s10.im * ya[1] + s9.im * yb[1], im: -(s10.re * ya[1] + s9.re * yb[1]) };
        f1[u] = s5.minus(s6);
        f4[u] = s5.plus(s6);
        let s11 = Complex { re: s0.re + (s7.re * yb[0] + s8.re * ya[0]), im: s0.im + (s7.im * yb[0] + s8.im * ya[0]) };
        let s12 = Complex { re: s9.im * ya[1] - s10.im * yb[1], im: s10.re * yb[1] - s9.re * ya[1] };
        f2[u] = s11.plus(s12);
        f3[u] = s11.minus(s12);
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::model;
    use super::*;

    #[test]
    fn matches_the_definition() {
        let signal = |n: usize| Complex { re: ((n * 7919) % 1000) as f32 / 500.0 - 1.0, im: ((n * 104729) % 1000) as f32 / 500.0 - 1.0 };
        let mut output = [Complex::default(); SIZE];
        forward(model(), &mut output, signal);
        for k in [0, 1, 2, 5, 63, 64, 191, 192, 479, 480, 481, 700, 959] {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for n in 0..SIZE {
                let (sin, cos) = (-2.0 * std::f64::consts::PI * ((k * n) % SIZE) as f64 / SIZE as f64).sin_cos();
                let value = signal(n);
                re += f64::from(value.re) * cos - f64::from(value.im) * sin;
                im += f64::from(value.re) * sin + f64::from(value.im) * cos;
            }
            let (re, im) = (re / SIZE as f64, im / SIZE as f64);
            assert!((f64::from(output[k].re) - re).abs() < 1e-6 && (f64::from(output[k].im) - im).abs() < 1e-6, "bin {k}");
        }
    }
}

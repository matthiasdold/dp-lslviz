//! Biquads: second-order IIR filter sections, the building block of the
//! high-pass, low-pass and (when the comb doesn't fit) notch filters.
//!
//! Coefficients follow the "Audio EQ Cookbook" (R. Bristow-Johnson): the
//! bilinear transform, pre-warped so the design frequency is exact. Two
//! sections with the Q values in [`BUTTERWORTH4_Q`] make a 4th-order
//! Butterworth filter, the same as `scipy.signal.butter(4, …)`.
//!
//! A [`Section`] runs **all channels of one sample at once**: the state is
//! one value per channel, so the inner loop goes across channels, where
//! there is no dependency from one iteration to the next. The compiler turns
//! such loops into SIMD code (several channels per instruction). Along time
//! a biquad can't be vectorised, because every output depends on the
//! previous one.
//!
//! Everything runs in `f64`: a 0.1 Hz high-pass at 22 kHz has its poles
//! within 3·10⁻⁵ of the unit circle, too close for `f32` arithmetic.

use std::f64::consts::PI;

/// Q of the two sections of a 4th-order Butterworth filter:
/// `1 / (2 sin((2k − 1)π / 8))` for k = 2, 1.
pub const BUTTERWORTH4_Q: [f64; 2] = [0.541_196_100_146_197, 1.306_562_964_876_376_6];

/// The coefficients of one section, normalised so that `a0 = 1`:
/// `H(z) = (b0 + b1 z⁻¹ + b2 z⁻²) / (1 + a1 z⁻¹ + a2 z⁻²)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// `(cos ω0, 1 − cos ω0, α)` for frequency `f` at rate `fs` and quality `q`.
/// `1 − cos` is computed as `2 sin²(ω0/2)`, which stays precise for very
/// low frequencies (where `cos ω0` rounds to almost exactly 1).
fn omega(f: f64, fs: f64, q: f64) -> (f64, f64, f64) {
    let w0 = 2.0 * PI * f / fs;
    let half = (w0 / 2.0).sin();
    (w0.cos(), 2.0 * half * half, w0.sin() / (2.0 * q))
}

impl Coeffs {
    fn normalised(b: [f64; 3], a: [f64; 3]) -> Coeffs {
        Coeffs {
            b0: b[0] / a[0],
            b1: b[1] / a[0],
            b2: b[2] / a[0],
            a1: a[1] / a[0],
            a2: a[2] / a[0],
        }
    }

    pub fn low_pass(f: f64, fs: f64, q: f64) -> Coeffs {
        let (cos, one_minus_cos, alpha) = omega(f, fs, q);
        let b = one_minus_cos / 2.0;
        Coeffs::normalised([b, 2.0 * b, b], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    pub fn high_pass(f: f64, fs: f64, q: f64) -> Coeffs {
        let (cos, _, alpha) = omega(f, fs, q);
        let b = (1.0 + cos) / 2.0;
        Coeffs::normalised([b, -2.0 * b, b], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    /// A notch at `f`; `q = f / bandwidth` (−3 dB width).
    pub fn notch(f: f64, fs: f64, q: f64) -> Coeffs {
        let (cos, _, alpha) = omega(f, fs, q);
        Coeffs::normalised(
            [1.0, -2.0 * cos, 1.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    /// Gain at DC (the output for a constant input of 1).
    pub fn dc_gain(&self) -> f64 {
        (self.b0 + self.b1 + self.b2) / (1.0 + self.a1 + self.a2)
    }

    /// Magnitude of the frequency response at `f` (for tests and the UI).
    pub fn gain_at(&self, f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        // |p0 + p1 e^{-jw} + p2 e^{-2jw}| as real and imaginary parts.
        let mag = |p0: f64, p1: f64, p2: f64| {
            let re = p0 + p1 * w.cos() + p2 * (2.0 * w).cos();
            let im = p1 * w.sin() + p2 * (2.0 * w).sin();
            re.hypot(im)
        };
        mag(self.b0, self.b1, self.b2) / mag(1.0, self.a1, self.a2)
    }
}

/// One biquad running on `channels` channels, with its own state per
/// channel (transposed direct form II: two state values per channel).
#[derive(Clone, Debug)]
pub struct Section {
    k: Coeffs,
    s1: Vec<f64>,
    s2: Vec<f64>,
}

impl Section {
    pub fn new(k: Coeffs, channels: usize) -> Section {
        Section {
            k,
            s1: vec![0.0; channels],
            s2: vec![0.0; channels],
        }
    }

    pub fn coeffs(&self) -> Coeffs {
        self.k
    }

    /// Filters one sample of every channel in place.
    ///
    /// **Hot path:** no allocation; the loop runs across channels and
    /// vectorises.
    #[inline]
    pub fn run(&mut self, frame: &mut [f64]) {
        let Coeffs { b0, b1, b2, a1, a2 } = self.k;
        for ((x, s1), s2) in frame.iter_mut().zip(&mut self.s1).zip(&mut self.s2) {
            let input = *x;
            let y = b0 * input + *s1;
            *s1 = b1 * input - a1 * y + *s2;
            *s2 = b2 * input - a2 * y;
            *x = y;
        }
    }

    /// Sets the state as if `frame` (one constant input per channel) had
    /// always been the input, and replaces `frame` by the resulting constant
    /// output: the input of the next section. This is what
    /// `scipy.signal.lfilter_zi` does. Without it, a signal with a DC offset
    /// would start with a large step response.
    pub fn prime(&mut self, frame: &mut [f64]) {
        let Coeffs { b1, b2, a1, a2, .. } = self.k;
        let g = self.k.dc_gain();
        for ((x, s1), s2) in frame.iter_mut().zip(&mut self.s1).zip(&mut self.s2) {
            let y = g * *x;
            *s2 = b2 * *x - a2 * y;
            *s1 = b1 * *x - a1 * y + *s2;
            *x = y;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cascade_gain(sections: &[Coeffs], f: f64, fs: f64) -> f64 {
        sections.iter().map(|k| k.gain_at(f, fs)).product()
    }

    #[test]
    fn butterworth_sections_have_the_textbook_response() {
        let fs = 1000.0;
        let hp: Vec<_> = BUTTERWORTH4_Q
            .iter()
            .map(|&q| Coeffs::high_pass(1.0, fs, q))
            .collect();
        // −3 dB at the cut-off, 4th order (−80 dB/decade) below it.
        assert!((cascade_gain(&hp, 1.0, fs) - 0.5f64.sqrt()).abs() < 1e-9);
        assert!((cascade_gain(&hp, 0.1, fs) - 1e-4).abs() < 1e-6);
        assert!((cascade_gain(&hp, 50.0, fs) - 1.0).abs() < 1e-6);
        assert!(hp.iter().all(|k| k.dc_gain().abs() < 1e-12));

        let lp: Vec<_> = BUTTERWORTH4_Q
            .iter()
            .map(|&q| Coeffs::low_pass(100.0, fs, q))
            .collect();
        assert!((cascade_gain(&lp, 100.0, fs) - 0.5f64.sqrt()).abs() < 1e-9);
        assert!((cascade_gain(&lp, 1.0, fs) - 1.0).abs() < 1e-6);
        assert!(cascade_gain(&lp, 300.0, fs) < 0.01);
    }

    #[test]
    fn very_low_cutoffs_stay_precise() {
        // 0.1 Hz at 22 kHz: still −3 dB at the cut-off.
        let hp: Vec<_> = BUTTERWORTH4_Q
            .iter()
            .map(|&q| Coeffs::high_pass(0.1, 22_000.0, q))
            .collect();
        assert!((cascade_gain(&hp, 0.1, 22_000.0) - 0.5f64.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn notch_removes_its_frequency_only() {
        let k = Coeffs::notch(50.0, 1000.0, 50.0 / 2.0);
        assert!(k.gain_at(50.0, 1000.0) < 1e-9);
        assert!((k.gain_at(49.0, 1000.0) - 0.5f64.sqrt()).abs() < 0.01);
        assert!((k.dc_gain() - 1.0).abs() < 1e-12);
    }

    /// The vectorised transposed form II matches the textbook difference
    /// equation (direct form I), computed sample by sample:
    /// `y[n] = b0 x[n] + b1 x[n−1] + b2 x[n−2] − a1 y[n−1] − a2 y[n−2]`.
    #[test]
    fn matches_the_difference_equation() {
        let k = Coeffs::high_pass(2.0, 500.0, BUTTERWORTH4_Q[1]);
        let x: Vec<f64> = (0..2000)
            .map(|n| (n as f64 * 0.37).sin() * 3.0 + (n % 17) as f64)
            .collect();
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        let mut s = Section::new(k, 1);
        for &xn in &x {
            let yn = k.b0 * xn + k.b1 * x1 + k.b2 * x2 - k.a1 * y1 - k.a2 * y2;
            (x2, x1, y2, y1) = (x1, xn, y1, yn);
            let mut v = [xn];
            s.run(&mut v);
            assert!(
                (v[0] - yn).abs() < 1e-9 * (1.0 + yn.abs()),
                "{} vs {yn}",
                v[0]
            );
        }
    }

    #[test]
    fn priming_starts_in_the_steady_state() {
        let mut s = Section::new(Coeffs::low_pass(10.0, 1000.0, 0.7), 2);
        let mut frame = [3.0, -2.0];
        s.prime(&mut frame);
        for _ in 0..100 {
            let mut x = [3.0, -2.0];
            s.run(&mut x);
            assert!((x[0] - 3.0).abs() < 1e-12 && (x[1] + 2.0).abs() < 1e-12);
        }
    }
}

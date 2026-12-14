//! The mains notch as a comb filter: removes the mains frequency **and all
//! its harmonics** for about 6 operations per value, however many harmonics
//! there are. At 22 kHz with 50 Hz mains that is 219 notches, which as
//! separate biquads would cost ~40× more.
//!
//! The textbook comb (`scipy.signal.iircomb`) is
//!
//! ```text
//!   H(z) = b · (1 − z^−D) / (1 − a·z^−D),    D = fs / f0 (an integer)
//! ```
//!
//! Its zeros sit on every multiple of f0, **including 0 Hz**: it would also
//! remove DC and everything slower than about one notch width, acting like a
//! ~1 Hz high-pass the user never asked for. So this one cancels the pole
//! and the zero at 0 Hz:
//!
//! ```text
//!   H(z) = b · (1 − z^−D)/(1 − z^−1) · (1 − r·z^−1)/(1 − a·z^−D),   r = a^(1/D)
//! ```
//!
//! computed in three steps per sample and channel:
//! `u` = running sum of the last D inputs (that is the first fraction),
//! `v = u[n] − r·u[n−1]`, then `y[n] = b·v + a·y[n−D]`.
//! The gain is 1 at DC and between the notches (within 0.2 %), 0 on every
//! harmonic, and the −3 dB width of each notch is the configured width.

use std::f64::consts::PI;

/// A comb notch running on `channels` channels.
#[derive(Clone, Debug)]
pub struct Comb {
    channels: usize,
    /// Delay in samples: `fs / f0`.
    d: usize,
    b: f64,
    a: f64,
    r: f64,
    /// Last D inputs and outputs, `[D][channels]`, as rings at `pos`.
    x: Vec<f64>,
    y: Vec<f64>,
    /// Running sum of the last D inputs, per channel.
    u: Vec<f64>,
    pos: usize,
}

impl Comb {
    /// A comb for mains `f0` with notches `width` Hz wide (−3 dB), at rate
    /// `fs`. `None` if `fs / f0` is not an integer of at least 4 (then use
    /// biquad notches).
    pub fn new(f0: f64, width: f64, fs: f64, channels: usize) -> Option<Comb> {
        let ratio = fs / f0;
        let d = ratio.round();
        if (ratio - d).abs() > 1e-9 || d < 4.0 || !(width > 0.0 && width < f0 / 2.0) {
            return None;
        }
        let d = d as usize;
        // scipy's iircomb with Q = f0 / width: β = tan(D·Δω/4), Δω = 2π·width/fs.
        let beta = (PI * width / (2.0 * f0)).tan();
        let a = (1.0 - beta) / (1.0 + beta);
        Some(Comb {
            channels,
            d,
            b: 1.0 / (1.0 + beta),
            a,
            r: a.powf(1.0 / d as f64),
            x: vec![0.0; d * channels],
            y: vec![0.0; d * channels],
            u: vec![0.0; channels],
            pos: 0,
        })
    }

    /// The delay in samples (`fs / f0`).
    pub fn delay(&self) -> usize {
        self.d
    }

    /// Gain for a constant input (≈ 1).
    pub fn dc_gain(&self) -> f64 {
        let d = self.d as f64;
        self.b * d * (1.0 - self.r) / (1.0 - self.a)
    }

    /// Filters one sample of every channel in place.
    ///
    /// **Hot path:** no allocation; the loop runs across channels.
    #[inline]
    pub fn run(&mut self, frame: &mut [f64]) {
        let c = self.channels;
        let row = self.pos * c..(self.pos + 1) * c;
        let (b, a, r) = (self.b, self.a, self.r);
        let x_old = &mut self.x[row.clone()];
        let y_old = &mut self.y[row];
        for (((v, xd), yd), u) in frame.iter_mut().zip(x_old).zip(y_old).zip(&mut self.u) {
            let input = *v;
            let u_new = *u + input - *xd;
            let y = b * (u_new - r * *u) + a * *yd;
            *u = u_new;
            *xd = input;
            *yd = y;
            *v = y;
        }
        self.pos += 1;
        if self.pos == self.d {
            self.pos = 0;
        }
    }

    /// Sets the state as if `frame` (one constant per channel) had always
    /// been the input (see `Section::prime`).
    pub fn prime(&mut self, frame: &[f64]) {
        let c = self.channels;
        let g = self.dc_gain();
        for k in 0..self.d {
            self.x[k * c..(k + 1) * c].copy_from_slice(frame);
            for (y, &x) in self.y[k * c..(k + 1) * c].iter_mut().zip(frame) {
                *y = g * x;
            }
        }
        for (u, &x) in self.u.iter_mut().zip(frame) {
            *u = self.d as f64 * x;
        }
        self.pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steady-state amplitude of a sine at `f` through the comb (fs 1 kHz).
    fn amplitude(comb: &mut Comb, f: f64) -> f64 {
        let fs = 1000.0;
        let mut peak = 0.0f64;
        for n in 0..4000 {
            let mut v = [(2.0 * PI * f * n as f64 / fs).sin()];
            comb.run(&mut v);
            if n >= 3000 {
                peak = peak.max(v[0].abs());
            }
        }
        peak
    }

    #[test]
    fn removes_every_harmonic_but_keeps_dc() {
        let new = || Comb::new(50.0, 2.0, 1000.0, 1).expect("1000 / 50 is an integer");
        for f in [50.0, 100.0, 250.0, 450.0] {
            assert!(amplitude(&mut new(), f) < 1e-3, "{f} Hz");
        }
        for f in [25.0, 75.0, 10.0] {
            assert!((amplitude(&mut new(), f) - 1.0).abs() < 0.01, "{f} Hz");
        }
        // −3 dB one half-width away from the notch.
        assert!((amplitude(&mut new(), 51.0) - 0.5f64.sqrt()).abs() < 0.02);
        // DC passes.
        let mut comb = new();
        assert!((comb.dc_gain() - 1.0).abs() < 0.002);
        let mut v = [0.0];
        for _ in 0..5000 {
            v = [5.0];
            comb.run(&mut v);
        }
        assert!((v[0] - 5.0).abs() < 0.01, "{}", v[0]);
    }

    #[test]
    fn needs_an_integer_ratio() {
        assert!(Comb::new(60.0, 2.0, 1000.0, 1).is_none());
        assert_eq!(
            Comb::new(50.0, 2.0, 22_000.0, 1).map(|c| c.delay()),
            Some(440)
        );
    }

    #[test]
    fn priming_starts_in_the_steady_state() {
        let mut comb = Comb::new(50.0, 2.0, 1000.0, 2).expect("integer ratio");
        comb.prime(&[100.0, -7.0]);
        let g = comb.dc_gain();
        for _ in 0..50 {
            let mut v = [100.0, -7.0];
            comb.run(&mut v);
            assert!((v[0] - 100.0 * g).abs() < 1e-9 && (v[1] + 7.0 * g).abs() < 1e-9);
        }
    }
}

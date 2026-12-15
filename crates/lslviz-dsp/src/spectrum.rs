//! Spectra: a real-input FFT, Welch power spectral densities (PSD) and the
//! pieces of a short-time Fourier transform (STFT) for time-frequency
//! displays (TFR).
//!
//! Pure Rust, no dependency (AGENTS.md): an iterative radix-2 FFT, so
//! lengths are powers of two. A "1 s" Welch segment at 22 kHz therefore
//! becomes 16 384 samples (0.74 s, 1.3 Hz resolution); callers pick the
//! nearest power of two with [`fft_len`].
//!
//! Everything allocates at construction and never afterwards: the
//! spectral thread calls these many times a second (AGENTS.md hot-path
//! rules; tested with the counting allocator).

use std::f64::consts::PI;

use crate::{Chain, FilterSpec, SpecError};

/// A complex number (just the two parts; no operator overloading needed for
/// the few places that use it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Complex {
    re: f32,
    im: f32,
}

/// The power-of-two FFT length nearest to `seconds` at `rate` (at least 16).
pub fn fft_len(seconds: f64, rate: f64) -> usize {
    let n = (seconds * rate).max(16.0);
    // Nearest on a log scale: 22 000 → 16 384, 1 000 → 1 024.
    let exp = n.log2().round().clamp(4.0, 24.0) as u32;
    1usize << exp
}

/// The FFT of a real signal of length `n` (a power of two ≥ 4), computed
/// as a complex FFT of length `n / 2`: even samples as real parts, odd ones
/// as imaginary parts, then one pass that separates the two (the standard
/// "real FFT via half-length complex FFT" trick; half the work of a
/// complex FFT of length `n`).
#[derive(Clone, Debug)]
pub struct RealFft {
    n: usize,
    /// Bit-reversed index of each position (length `n / 2`).
    rev: Vec<u32>,
    /// `e^(−2πik/(n/2))` for `k < n/4`: the complex FFT's twiddles.
    twiddle: Vec<Complex>,
    /// `e^(−2πik/n)` for `k ≤ n/2`: the separation pass.
    split: Vec<Complex>,
    buf: Vec<Complex>,
}

impl RealFft {
    /// `None` unless `n` is a power of two ≥ 4.
    pub fn new(n: usize) -> Option<RealFft> {
        if n < 4 || !n.is_power_of_two() {
            return None;
        }
        let half = n / 2;
        let bits = half.trailing_zeros();
        let rev = (0..half as u32)
            .map(|i| {
                if bits == 0 {
                    0
                } else {
                    i.reverse_bits() >> (32 - bits)
                }
            })
            .collect();
        let unit = |k: usize, len: usize| {
            let a = -2.0 * PI * k as f64 / len as f64;
            Complex {
                re: a.cos() as f32,
                im: a.sin() as f32,
            }
        };
        Some(RealFft {
            n,
            rev,
            twiddle: (0..(half / 2).max(1)).map(|k| unit(k, half)).collect(),
            split: (0..=half).map(|k| unit(k, n)).collect(),
            buf: vec![Complex::default(); half],
        })
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// `|X[k]|²` for `k = 0 ..= n/2` of the real signal `input` (length
    /// `n`), into `out` (length `n/2 + 1`).
    ///
    /// **Hot path:** no allocation.
    pub fn power(&mut self, input: &[f32], out: &mut [f32]) {
        let half = self.n / 2;
        assert!(
            input.len() == self.n && out.len() == half + 1,
            "FFT buffer lengths"
        );
        // Pack (even, odd) pairs as complex numbers, in bit-reversed order.
        let (pairs, _) = input.as_chunks::<2>();
        for (i, p) in pairs.iter().enumerate() {
            self.buf[self.rev[i] as usize] = Complex { re: p[0], im: p[1] };
        }
        self.butterflies();
        // Separate the two interleaved real transforms:
        // X[k] = (Z[k] + conj(Z[h−k])) / 2 − i·w^k · (Z[k] − conj(Z[h−k])) / 2
        for (k, o) in out.iter_mut().enumerate() {
            let a = self.buf[k % half];
            let b = self.buf[(half - k) % half];
            let (er, ei) = ((a.re + b.re) * 0.5, (a.im - b.im) * 0.5);
            let (or, oi) = ((a.im + b.im) * 0.5, (b.re - a.re) * 0.5);
            let w = self.split[k];
            let re = er + w.re * or - w.im * oi;
            let im = ei + w.re * oi + w.im * or;
            *o = re * re + im * im;
        }
    }

    /// The in-place radix-2 complex FFT on `buf` (already bit-reversed).
    fn butterflies(&mut self) {
        let half = self.buf.len();
        let mut size = 2;
        while size <= half {
            let step = half / size; // twiddle stride for this stage
            for block in self.buf.chunks_exact_mut(size) {
                let (lo, hi) = block.split_at_mut(size / 2);
                for (j, (a, b)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                    let w = self.twiddle[j * step];
                    let t = Complex {
                        re: w.re * b.re - w.im * b.im,
                        im: w.re * b.im + w.im * b.re,
                    };
                    *b = Complex {
                        re: a.re - t.re,
                        im: a.im - t.im,
                    };
                    *a = Complex {
                        re: a.re + t.re,
                        im: a.im + t.im,
                    };
                }
            }
            size *= 2;
        }
    }
}

/// A periodic Hann window of length `n` (the usual one for spectra).
pub fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()) as f32)
        .collect()
}

/// One segment's power spectral density, as Welch's method computes it
/// (and `scipy.signal.welch` with `detrend="constant"`, a Hann window and a
/// one-sided density): the mean is removed, the segment windowed and
/// transformed; the result is in signal units² per Hz.
#[derive(Clone, Debug)]
pub struct Periodogram {
    fft: RealFft,
    window: Vec<f32>,
    frame: Vec<f32>,
    power: Vec<f32>,
    /// `1 / (rate · Σ window²)`.
    scale: f32,
    rate: f64,
}

impl Periodogram {
    /// `None` unless `n` is a power of two ≥ 4.
    pub fn new(n: usize, rate: f64) -> Option<Periodogram> {
        let window = hann(n);
        let energy: f64 = window.iter().map(|&w| f64::from(w) * f64::from(w)).sum();
        Some(Periodogram {
            fft: RealFft::new(n)?,
            window,
            frame: vec![0.0; n],
            power: vec![0.0; n / 2 + 1],
            scale: (1.0 / (rate * energy)) as f32,
            rate,
        })
    }

    pub fn len(&self) -> usize {
        self.fft.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// Number of frequency bins (`n/2 + 1`, DC to Nyquist).
    pub fn bins(&self) -> usize {
        self.power.len()
    }

    /// Frequency of bin `k` in Hz.
    pub fn frequency(&self, k: usize) -> f64 {
        k as f64 * self.rate / self.fft.len() as f64
    }

    /// The density of `segment` (length `n`), bin by bin into `out`
    /// (length [`Periodogram::bins`]).
    ///
    /// **Hot path:** no allocation.
    pub fn density(&mut self, segment: &[f32], out: &mut [f32]) {
        let mean = segment.iter().map(|&v| f64::from(v)).sum::<f64>() / segment.len() as f64;
        let mean = mean as f32;
        for ((f, &s), &w) in self.frame.iter_mut().zip(segment).zip(&self.window) {
            *f = (s - mean) * w;
        }
        self.fft.power(&self.frame, &mut self.power);
        let last = self.power.len() - 1;
        for (k, (o, &p)) in out.iter_mut().zip(&self.power).enumerate() {
            // One-sided: every bin but DC and Nyquist stands for ± k.
            let both = if k == 0 || k == last { 1.0 } else { 2.0 };
            *o = p * self.scale * both;
        }
    }
}

/// Welch's method, incrementally: each new segment is transformed once and
/// folded into an exponential average per channel (time constant
/// `average_s`). The first segments form a plain mean, so the estimate is
/// usable at once.
#[derive(Clone, Debug)]
pub struct Welch {
    periodogram: Periodogram,
    channels: usize,
    /// Channel-major: `bins` values per channel.
    average: Vec<f32>,
    one: Vec<f32>,
    /// Weight of a new segment in the exponential average.
    alpha: f32,
    segments: u64,
}

impl Welch {
    /// Segments of `n` samples (a power of two) arriving every `hop_s`
    /// seconds, averaged over ≈ `average_s` seconds.
    pub fn new(n: usize, rate: f64, channels: usize, hop_s: f64, average_s: f64) -> Option<Welch> {
        let periodogram = Periodogram::new(n, rate)?;
        let bins = periodogram.bins();
        Some(Welch {
            periodogram,
            channels,
            average: vec![0.0; bins * channels],
            one: vec![0.0; bins],
            alpha: (1.0 - (-hop_s / average_s.max(hop_s)).exp()) as f32,
            segments: 0,
        })
    }

    pub fn periodogram(&self) -> &Periodogram {
        &self.periodogram
    }

    /// Adds channel `ch`'s next segment (length `n`). Call for every
    /// channel, then [`Welch::end_segment`].
    ///
    /// **Hot path:** no allocation.
    pub fn add(&mut self, ch: usize, segment: &[f32]) {
        let bins = self.one.len();
        self.periodogram.density(segment, &mut self.one);
        // Running mean for the first segments, then exponential.
        let w = self.alpha.max(1.0 / (self.segments as f32 + 1.0));
        for (a, &p) in self.average[ch * bins..(ch + 1) * bins]
            .iter_mut()
            .zip(&self.one)
        {
            *a += w * (p - *a);
        }
    }

    /// Forgets all segments (after the input changed, e.g. a re-filter).
    pub fn reset(&mut self) {
        self.average.fill(0.0);
        self.segments = 0;
    }

    pub fn end_segment(&mut self) {
        self.segments += 1;
    }

    /// Segments averaged so far.
    pub fn segments(&self) -> u64 {
        self.segments
    }

    /// The averaged density of channel `ch` (index into the channels the
    /// estimator was made for), DC to Nyquist.
    pub fn density(&self, ch: usize) -> &[f32] {
        let bins = self.one.len();
        &self.average[ch * bins..(ch + 1) * bins]
    }

    pub fn channels(&self) -> usize {
        self.channels
    }
}

/// Lowers the sampling rate by an integer factor: a 4th-order Butterworth
/// low-pass (the anti-aliasing filter), then every `factor`-th output
/// sample. (Keeping every n-th sample *without* that filter would fold
/// higher frequencies into the band; the AGENTS.md rule against it is about
/// that.)
#[derive(Clone, Debug)]
pub struct Decimator {
    filter: Chain,
    factor: usize,
    phase: usize,
}

impl Decimator {
    /// From `rate` down to `rate / factor`, passing up to `cutoff_hz`
    /// (keep it below 0.45 × the new rate).
    pub fn new(rate: f64, factor: usize, cutoff_hz: f64) -> Result<Decimator, SpecError> {
        let factor = factor.max(1);
        let spec = FilterSpec {
            low_pass_hz: (factor > 1).then_some(cutoff_hz),
            ..FilterSpec::default()
        };
        Ok(Decimator {
            filter: Chain::new(&spec, rate, 1)?,
            factor,
            phase: 0,
        })
    }

    pub fn factor(&self) -> usize {
        self.factor
    }

    /// Forgets the filter state (before data that doesn't continue the
    /// previous input).
    pub fn reset(&mut self) {
        self.filter.reset();
        self.phase = 0;
    }

    /// Filters `data` (one channel) in place and moves every `factor`-th
    /// filtered sample to the front. Returns how many there are: the
    /// output is `data[..returned]`. (Written in place, front to back: the
    /// output position never passes the input position.)
    ///
    /// **Hot path:** no allocation.
    pub fn process(&mut self, data: &mut [f32]) -> usize {
        self.filter.process(data);
        let mut out = 0;
        for i in 0..data.len() {
            if self.phase == 0 {
                data[out] = data[i];
                out += 1;
            }
            self.phase += 1;
            if self.phase == self.factor {
                self.phase = 0;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;

    /// The textbook DFT, for comparison.
    fn dft_power(x: &[f32]) -> Vec<f64> {
        let n = x.len();
        (0..=n / 2)
            .map(|k| {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, &v) in x.iter().enumerate() {
                    let a = -2.0 * PI * (k * i) as f64 / n as f64;
                    re += f64::from(v) * a.cos();
                    im += f64::from(v) * a.sin();
                }
                re * re + im * im
            })
            .collect()
    }

    #[test]
    fn real_fft_matches_the_textbook_dft() {
        for n in [4, 8, 64, 1024] {
            let x: Vec<f32> = (0..n)
                .map(|i| ((i * 7919) % 101) as f32 / 50.0 - 1.0 + (i as f32 * 0.3).sin())
                .collect();
            let mut fft = RealFft::new(n).expect("power of two");
            let mut out = vec![0.0; n / 2 + 1];
            fft.power(&x, &mut out);
            for (k, (&a, b)) in out.iter().zip(dft_power(&x)).enumerate() {
                let tol = 1e-4 * b.max(1.0) * (n as f64).log2();
                assert!((f64::from(a) - b).abs() < tol, "n {n} bin {k}: {a} vs {b}");
            }
        }
        assert!(RealFft::new(1000).is_none() && RealFft::new(2).is_none());
    }

    #[test]
    fn lengths_round_to_the_nearest_power_of_two() {
        assert_eq!(fft_len(1.0, 22_000.0), 16_384);
        assert_eq!(fft_len(1.0, 1_000.0), 1_024);
        assert_eq!(fft_len(1.0, 5_000.0), 4_096);
        assert_eq!(fft_len(0.5, 500.0), 256);
        assert_eq!(fft_len(0.0, 500.0), 16);
    }

    #[test]
    fn welch_density_has_the_right_level() {
        // A 50 Hz sine of amplitude 2 plus white noise of variance σ² at
        // 1 kHz: the noise floor is 2σ²/fs per Hz (one-sided), and the
        // sine's power A²/2 = 2 sits in the peak (summed over its bins).
        let (rate, n) = (1_000.0, 1_024);
        // An average over all segments (as `scipy.signal.welch`); a 4 s
        // exponential average of this noise would be ±12 % off by chance.
        let mut welch = Welch::new(n, rate, 1, 0.256, 1e9).expect("power of two");
        let mut seed = 12_345u64;
        let mut noise = || {
            // Sum of 12 uniforms − 6: close to normal, variance 1.
            (0..12)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    (seed >> 40) as f32 / (1u64 << 24) as f32
                })
                .sum::<f32>()
                - 6.0
        };
        let sigma = 0.5f32;
        let signal: Vec<f32> = (0..60_000)
            .map(|i| 2.0 * (2.0 * PI * 50.0 * i as f64 / rate).sin() as f32 + sigma * noise())
            .collect();
        for start in (0..signal.len() - n).step_by(256) {
            welch.add(0, &signal[start..start + n]);
            welch.end_segment();
        }
        let d = welch.density(0);
        let df = rate / n as f64;
        let floor: f64 = d[300..400].iter().map(|&v| f64::from(v)).sum::<f64>() / 100.0;
        let expected_floor = 2.0 * f64::from(sigma * sigma) / rate;
        assert!(
            (floor / expected_floor - 1.0).abs() < 0.1,
            "floor {floor} vs {expected_floor}"
        );
        let k50 = (50.0 / df).round() as usize;
        let peak: f64 = d[k50 - 4..=k50 + 4]
            .iter()
            .map(|&v| f64::from(v) * df)
            .sum();
        assert!(
            (peak / 2.0 - 1.0).abs() < 0.05,
            "sine power {peak}, expected 2"
        );
        assert!((welch.periodogram().frequency(k50) - 50.0).abs() < df);
    }

    #[test]
    fn decimation_keeps_the_band_and_removes_what_would_alias() {
        // 22 kHz → 500 Hz (factor 44), low-pass at 200 Hz.
        let rate = 22_000.0;
        let mut d = Decimator::new(rate, 44, 200.0).expect("valid");
        let amplitude_after = |d: &mut Decimator, f: f64| {
            let mut x: Vec<f32> = (0..44_000)
                .map(|i| (2.0 * PI * f * i as f64 / rate).sin() as f32)
                .collect();
            let m = d.process(&mut x);
            assert_eq!(m, 1_000);
            let tail = &x[m / 2..m];
            (tail.iter().map(|&v| f64::from(v * v)).sum::<f64>() / tail.len() as f64 * 2.0).sqrt()
        };
        assert_eq!(d.factor(), 44);
        let pass = amplitude_after(&mut d, 40.0);
        assert!((pass - 1.0).abs() < 0.02, "40 Hz kept: {pass}");
        let mut d = Decimator::new(rate, 44, 200.0).expect("valid");
        // 2 kHz would alias to 0 Hz at 500 Hz sampling: must be gone.
        let stop = amplitude_after(&mut d, 2_000.0);
        assert!(stop < 1e-3, "2 kHz removed: {stop}");
    }

    #[test]
    fn spectra_do_not_allocate() {
        let n = 2_048;
        let mut welch = Welch::new(n, 1_000.0, 2, 0.5, 2.0).expect("power of two");
        let mut p = Periodogram::new(256, 500.0).expect("power of two");
        let mut d = Decimator::new(22_000.0, 44, 200.0).expect("valid");
        let x: Vec<f32> = (0..n).map(|i| (i as f32 * 0.1).sin()).collect();
        let mut col = vec![0.0; p.bins()];
        let mut scratch = vec![0.5f32; 4_400];
        assert_no_alloc(|| {
            for _ in 0..3 {
                welch.add(0, &x);
                welch.add(1, &x);
                welch.end_segment();
            }
            p.density(&x[..256], &mut col);
            welch.reset();
            welch.add(0, &x);
            assert_eq!(d.process(&mut scratch), 100);
            d.reset();
        });
        assert_eq!(welch.segments(), 0);
    }
}

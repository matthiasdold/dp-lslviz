//! The filter chain of one stream: CAR → high-pass → low-pass → notch,
//! applied in place to interleaved chunks (`s0c0 s0c1 … s1c0 …`), as they
//! arrive from LSL. All stages are linear, so the order changes nothing
//! mathematically; CAR comes first because it needs all channels of a
//! sample at once, which the interleaved layout gives for free.
//!
//! A [`FilterSpec`] is the setting (plain values, cheap to clone and
//! compare); a [`Chain`] is the running filter built from it, with all its
//! state allocated up front. Building a chain allocates, so the window
//! builds it and hands it to the ingest thread, where
//! [`Chain::process`] never allocates.

use std::fmt;

use crate::biquad::{BUTTERWORTH4_Q, Coeffs, Section};
use crate::comb::Comb;

/// Default −3 dB width of each mains notch, in Hz.
pub const NOTCH_WIDTH_HZ: f64 = 2.0;
/// Highest filter frequency, as a fraction of the sampling rate (below
/// Nyquist, where the bilinear transform still behaves).
pub const MAX_FRACTION: f64 = 0.45;
/// Biquad notches at most, when the comb can't be used.
pub const MAX_NOTCHES: usize = 20;

/// The mains notch setting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Notch {
    /// 50 or 60 Hz.
    pub mains_hz: f64,
    /// −3 dB width of each notch.
    pub width_hz: f64,
}

impl Notch {
    pub fn new(mains_hz: f64) -> Notch {
        Notch {
            mains_hz,
            width_hz: NOTCH_WIDTH_HZ,
        }
    }
}

/// How a notch is implemented at a given sampling rate (shown in the UI).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NotchPlan {
    /// One comb filter: every harmonic up to Nyquist. `delay` = fs / f0.
    Comb { delay: usize },
    /// `count` biquad notches, for the harmonics up to `up_to_hz`.
    Biquads { count: usize, up_to_hz: f64 },
}

impl NotchPlan {
    pub fn for_rate(notch: Notch, rate: f64) -> NotchPlan {
        let ratio = rate / notch.mains_hz;
        if (ratio - ratio.round()).abs() < 1e-9 && ratio.round() >= 4.0 {
            return NotchPlan::Comb {
                delay: ratio.round() as usize,
            };
        }
        let count = ((MAX_FRACTION * rate / notch.mains_hz).floor() as usize).min(MAX_NOTCHES);
        NotchPlan::Biquads {
            count,
            up_to_hz: count as f64 * notch.mains_hz,
        }
    }
}

/// A stream's filter settings. The default is "no filtering".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilterSpec {
    /// Common average reference: subtract the mean of all channels (except
    /// `car_exclude`) from every channel.
    pub car: bool,
    /// Channel indices left out of the average (bad channels). They are
    /// still re-referenced.
    pub car_exclude: Vec<usize>,
    /// 4th-order Butterworth high-pass at this frequency.
    pub high_pass_hz: Option<f64>,
    /// 4th-order Butterworth low-pass at this frequency (with a high-pass:
    /// a band-pass).
    pub low_pass_hz: Option<f64>,
    pub notch: Option<Notch>,
}

impl FilterSpec {
    /// True if the chain would leave the data unchanged.
    pub fn is_identity(&self) -> bool {
        !self.car
            && self.high_pass_hz.is_none()
            && self.low_pass_hz.is_none()
            && self.notch.is_none()
    }
}

/// Short form for display: `CAR · HP 1 Hz · LP 100 Hz · notch 50 Hz`, or
/// `unfiltered`.
impl fmt::Display for FilterSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.car {
            parts.push(if self.car_exclude.is_empty() {
                "CAR".to_string()
            } else {
                format!("CAR (−{})", self.car_exclude.len())
            });
        }
        if let Some(hz) = self.high_pass_hz {
            parts.push(format!("HP {hz} Hz"));
        }
        if let Some(hz) = self.low_pass_hz {
            parts.push(format!("LP {hz} Hz"));
        }
        if let Some(n) = self.notch {
            parts.push(format!("notch {} Hz", n.mains_hz));
        }
        if parts.is_empty() {
            write!(f, "unfiltered")
        } else {
            write!(f, "{}", parts.join(" · "))
        }
    }
}

/// Why a [`FilterSpec`] can't run at a sampling rate.
#[derive(Clone, Debug, PartialEq)]
pub enum SpecError {
    /// A cut-off outside `0 < f < 0.45 · rate`.
    Frequency {
        what: &'static str,
        hz: f64,
        max: f64,
    },
    /// High-pass at or above the low-pass.
    EmptyBand { high_pass: f64, low_pass: f64 },
    /// The mains frequency has no harmonic below the limit, or the notch
    /// width is not in `0 < width < mains / 2`.
    Notch(Notch),
    /// CAR with every channel excluded.
    NoCarChannels,
    /// Irregular streams have no filters.
    NoRate,
}

// `Display` gives the error a readable message (Python: `__str__`).
impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpecError::Frequency { what, hz, max } => {
                write!(f, "{what} {hz} Hz must be above 0 and below {max:.0} Hz")
            }
            SpecError::EmptyBand {
                high_pass,
                low_pass,
            } => write!(
                f,
                "high-pass {high_pass} Hz must be below low-pass {low_pass} Hz"
            ),
            SpecError::Notch(n) => write!(
                f,
                "notch {} Hz (width {} Hz) doesn't fit this sampling rate",
                n.mains_hz, n.width_hz
            ),
            SpecError::NoCarChannels => write!(f, "CAR needs at least one included channel"),
            SpecError::NoRate => write!(f, "irregular streams can't be filtered"),
        }
    }
}

impl std::error::Error for SpecError {}

/// The running filters of one stream. See the module documentation.
#[derive(Clone, Debug)]
pub struct Chain {
    channels: usize,
    /// CAR weights: `1 / n` for included channels, 0 for excluded ones.
    car: Option<Vec<f32>>,
    sections: Vec<Section>,
    comb: Option<Comb>,
    /// One sample of all channels, in `f64`, while it runs through the
    /// stages.
    frame: Vec<f64>,
    /// Scratch for priming.
    steady: Vec<f64>,
    /// The state has been set from the first sample (see `prime`).
    primed: bool,
}

impl Chain {
    /// A chain that leaves the data unchanged.
    pub fn identity(channels: usize) -> Chain {
        Chain {
            channels,
            car: None,
            sections: Vec::new(),
            comb: None,
            frame: Vec::new(),
            steady: Vec::new(),
            primed: false,
        }
    }

    /// Builds the chain of `spec` for `channels` channels at `rate` Hz.
    /// Allocates all state here.
    pub fn new(spec: &FilterSpec, rate: f64, channels: usize) -> Result<Chain, SpecError> {
        if spec.is_identity() {
            return Ok(Chain::identity(channels));
        }
        if rate <= 0.0 {
            return Err(SpecError::NoRate);
        }
        let max = MAX_FRACTION * rate;
        let check = |what, hz: f64| {
            if hz > 0.0 && hz < max {
                Ok(hz)
            } else {
                Err(SpecError::Frequency { what, hz, max })
            }
        };
        let mut sections = Vec::new();
        if let Some(hz) = spec.high_pass_hz {
            let hz = check("high-pass", hz)?;
            for q in BUTTERWORTH4_Q {
                sections.push(Section::new(Coeffs::high_pass(hz, rate, q), channels));
            }
        }
        if let Some(hz) = spec.low_pass_hz {
            let hz = check("low-pass", hz)?;
            if let Some(high_pass) = spec.high_pass_hz
                && high_pass >= hz
            {
                return Err(SpecError::EmptyBand {
                    high_pass,
                    low_pass: hz,
                });
            }
            for q in BUTTERWORTH4_Q {
                sections.push(Section::new(Coeffs::low_pass(hz, rate, q), channels));
            }
        }
        let mut comb = None;
        if let Some(n) = spec.notch {
            if !(n.width_hz > 0.0 && n.width_hz < n.mains_hz / 2.0) || n.mains_hz >= max {
                return Err(SpecError::Notch(n));
            }
            match NotchPlan::for_rate(n, rate) {
                NotchPlan::Comb { .. } => {
                    comb = Some(
                        Comb::new(n.mains_hz, n.width_hz, rate, channels)
                            .ok_or(SpecError::Notch(n))?,
                    );
                }
                NotchPlan::Biquads { count, .. } => {
                    for k in 1..=count {
                        let f = k as f64 * n.mains_hz;
                        let k = Coeffs::notch(f, rate, f / n.width_hz);
                        sections.push(Section::new(k, channels));
                    }
                }
            }
        }
        let car = if spec.car {
            let included = (0..channels)
                .filter(|ch| !spec.car_exclude.contains(ch))
                .count();
            if included == 0 {
                return Err(SpecError::NoCarChannels);
            }
            let w = 1.0 / included as f32;
            Some(
                (0..channels)
                    .map(|ch| {
                        if spec.car_exclude.contains(&ch) {
                            0.0
                        } else {
                            w
                        }
                    })
                    .collect(),
            )
        } else {
            None
        };
        Ok(Chain {
            channels,
            car,
            sections,
            comb,
            frame: vec![0.0; channels],
            steady: vec![0.0; channels],
            primed: false,
        })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// True if [`Chain::process`] leaves the data unchanged.
    pub fn is_identity(&self) -> bool {
        self.car.is_none() && self.sections.is_empty() && self.comb.is_none()
    }

    /// Filters an interleaved chunk in place.
    ///
    /// The first sample after building (or [`Chain::reset`]) sets the
    /// filter state as if that sample had always been the input, so a
    /// signal with a DC offset doesn't start with a large transient.
    ///
    /// **Hot path:** no allocation, no lock. Per sample, every stage loops
    /// across the channels, which the compiler vectorises.
    pub fn process(&mut self, data: &mut [f32]) {
        if self.is_identity() {
            return;
        }
        debug_assert_eq!(data.len() % self.channels, 0, "incomplete sample in chunk");
        for samples in data.chunks_exact_mut(self.channels) {
            if let Some(weights) = &self.car {
                let mean: f32 = samples.iter().zip(weights).map(|(x, w)| x * w).sum();
                for x in samples.iter_mut() {
                    *x -= mean;
                }
            }
            for (f, &x) in self.frame.iter_mut().zip(samples.iter()) {
                *f = f64::from(x);
            }
            if !self.primed {
                self.prime();
            }
            for s in &mut self.sections {
                s.run(&mut self.frame);
            }
            if let Some(comb) = &mut self.comb {
                comb.run(&mut self.frame);
            }
            for (x, &f) in samples.iter_mut().zip(&self.frame) {
                *x = f as f32;
            }
        }
    }

    /// Forgets the state: the next sample primes the filters again.
    pub fn reset(&mut self) {
        self.primed = false;
    }

    /// Steady state for the current `frame` as a constant input.
    fn prime(&mut self) {
        self.steady.copy_from_slice(&self.frame);
        for s in &mut self.sections {
            s.prime(&mut self.steady);
        }
        if let Some(comb) = &mut self.comb {
            comb.prime(&self.steady);
        }
        self.primed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;
    use std::f64::consts::TAU;

    /// Steady-state amplitude of a sine at `f` Hz through `spec` (1 kHz,
    /// 1 ch): RMS · √2 over the last 5 s (whole periods for the test
    /// frequencies; the sampled peak would miss the top at high `f`).
    fn amplitude(spec: &FilterSpec, f: f64) -> f64 {
        let fs = 1000.0;
        let mut chain = Chain::new(spec, fs, 1).expect("valid spec");
        let mut x: Vec<f32> = (0..20_000)
            .map(|n| (TAU * f * n as f64 / fs).sin() as f32)
            .collect();
        chain.process(&mut x);
        let tail = &x[15_000..];
        let power: f64 = tail.iter().map(|&v| f64::from(v).powi(2)).sum();
        (2.0 * power / tail.len() as f64).sqrt()
    }

    #[test]
    fn band_pass_and_notch_attenuate_as_designed() {
        let spec = FilterSpec {
            high_pass_hz: Some(1.0),
            low_pass_hz: Some(100.0),
            ..FilterSpec::default()
        };
        assert!((amplitude(&spec, 10.0) - 1.0).abs() < 0.01);
        assert!((amplitude(&spec, 1.0) - 0.707).abs() < 0.01);
        assert!((amplitude(&spec, 100.0) - 0.707).abs() < 0.01);
        assert!(amplitude(&spec, 0.2) < 0.01);
        assert!(amplitude(&spec, 300.0) < 0.01);

        // 1000 / 50: comb. 1000 / 60 is not an integer: biquad notches.
        for mains in [50.0, 60.0] {
            let spec = FilterSpec {
                notch: Some(Notch::new(mains)),
                ..FilterSpec::default()
            };
            for k in 1..=7 {
                let a = amplitude(&spec, k as f64 * mains);
                assert!(a < 0.01, "{mains} Hz harmonic {k}: {a}");
            }
            let between = amplitude(&spec, 1.5 * mains);
            assert!((between - 1.0).abs() < 0.01, "{mains} Hz: {between}");
        }
        assert_eq!(
            NotchPlan::for_rate(Notch::new(60.0), 1000.0),
            NotchPlan::Biquads {
                count: 7,
                up_to_hz: 420.0
            }
        );
    }

    /// Every stage at once, on 3 channels at 1 kHz.
    fn full_spec() -> FilterSpec {
        FilterSpec {
            car: true,
            car_exclude: vec![1],
            high_pass_hz: Some(0.5),
            low_pass_hz: Some(200.0),
            notch: Some(Notch::new(50.0)),
        }
    }

    /// 3 channels × `n` samples of a deterministic, non-periodic signal
    /// with DC offsets, mains and noise.
    fn test_signal(n: usize) -> Vec<f32> {
        let mut rng: u64 = 12345;
        (0..n * 3)
            .map(|i| {
                rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = (rng >> 40) as f64 / (1u64 << 24) as f64 - 0.5;
                let t = (i / 3) as f64 / 1000.0;
                let ch = (i % 3) as f64;
                (100.0 * ch
                    + 10.0 * (TAU * (3.0 + ch) * t).sin()
                    + 5.0 * (TAU * 50.0 * t).sin()
                    + noise) as f32
            })
            .collect()
    }

    /// Real-time filtering: the state carries over from one chunk to the
    /// next, so cutting the stream into chunks of any size gives exactly
    /// (bit for bit) the output of one pass over the whole signal.
    #[test]
    fn chunked_processing_matches_one_pass() {
        let input = test_signal(5_000);
        let mut whole = input.clone();
        Chain::new(&full_spec(), 1000.0, 3)
            .expect("valid spec")
            .process(&mut whole);

        let mut chunked = input.clone();
        let mut chain = Chain::new(&full_spec(), 1000.0, 3).expect("valid spec");
        let mut rest = chunked.as_mut_slice();
        for len in [1, 7, 64, 333, 1, 2, 1000].iter().cycle() {
            let n = (len * 3).min(rest.len());
            let (chunk, tail) = rest.split_at_mut(n);
            chain.process(chunk);
            rest = tail;
            if rest.is_empty() {
                break;
            }
        }
        assert_eq!(whole, chunked);
    }

    /// Causal (no backward pass): the output up to sample k never depends
    /// on input after k.
    #[test]
    fn output_is_causal() {
        let a = test_signal(3_000);
        let mut b = a.clone();
        let k = 1_700;
        for v in &mut b[k * 3..] {
            *v = -*v * 7.0 + 3.0;
        }
        let run = |mut x: Vec<f32>| {
            Chain::new(&full_spec(), 1000.0, 3)
                .expect("valid spec")
                .process(&mut x);
            x
        };
        let (ya, yb) = (run(a), run(b));
        assert_eq!(ya[..k * 3], yb[..k * 3]);
        assert_ne!(ya[k * 3..], yb[k * 3..]);
    }

    #[test]
    fn car_subtracts_the_mean_of_included_channels() {
        let spec = FilterSpec {
            car: true,
            car_exclude: vec![2],
            ..FilterSpec::default()
        };
        let mut chain = Chain::new(&spec, 1000.0, 3).expect("valid spec");
        // Channel 2 is excluded: the mean is (1 + 3) / 2 = 2.
        let mut x = [1.0, 3.0, 100.0, 2.0, 4.0, 0.0];
        chain.process(&mut x);
        assert_eq!(x, [-1.0, 1.0, 98.0, -1.0, 1.0, -3.0]);
    }

    #[test]
    fn priming_avoids_the_offset_transient() {
        let spec = FilterSpec {
            high_pass_hz: Some(0.5),
            notch: Some(Notch::new(50.0)),
            ..FilterSpec::default()
        };
        let mut chain = Chain::new(&spec, 1000.0, 2).expect("valid spec");
        let mut x = vec![0.0f32; 2000];
        for s in x.as_chunks_mut::<2>().0 {
            s.copy_from_slice(&[1000.0, -300.0]); // big DC offsets
        }
        chain.process(&mut x);
        assert!(x.iter().all(|v| v.abs() < 1e-3), "{:?}", &x[..4]);
    }

    #[test]
    fn specs_display_in_short_form() {
        assert_eq!(FilterSpec::default().to_string(), "unfiltered");
        let spec = FilterSpec {
            car_exclude: vec![3],
            ..full_spec()
        };
        assert_eq!(
            spec.to_string(),
            "CAR (−1) · HP 0.5 Hz · LP 200 Hz · notch 50 Hz"
        );
    }

    #[test]
    fn invalid_settings_are_rejected() {
        let at = |spec: FilterSpec| Chain::new(&spec, 1000.0, 4).err();
        let hp = |hz| FilterSpec {
            high_pass_hz: Some(hz),
            ..FilterSpec::default()
        };
        assert!(matches!(at(hp(0.0)), Some(SpecError::Frequency { .. })));
        assert!(matches!(at(hp(600.0)), Some(SpecError::Frequency { .. })));
        let band = FilterSpec {
            low_pass_hz: Some(10.0),
            ..hp(20.0)
        };
        assert!(matches!(at(band), Some(SpecError::EmptyBand { .. })));
        let car = FilterSpec {
            car: true,
            car_exclude: vec![0, 1, 2, 3],
            ..FilterSpec::default()
        };
        assert_eq!(at(car), Some(SpecError::NoCarChannels));
        assert!(at(FilterSpec::default()).is_none());
    }

    #[test]
    fn processing_does_not_allocate() {
        let spec = FilterSpec {
            car: true,
            car_exclude: Vec::new(),
            high_pass_hz: Some(0.5),
            low_pass_hz: Some(200.0),
            notch: Some(Notch::new(50.0)),
        };
        let mut chain = Chain::new(&spec, 1000.0, 8).expect("valid spec");
        let mut x = vec![1.0f32; 8 * 500];
        assert_no_alloc(|| {
            chain.process(&mut x);
            chain.reset();
            chain.process(&mut x);
        });
    }
}

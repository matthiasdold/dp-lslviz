//! Sample index ↔ time for a regular-rate stream, from sparse anchors.
//!
//! ```text
//! anchor k:  (n_k, t_k)        t(n) = t_k + (n − n_k) / rate   for n_k ≤ n < n_{k+1}
//! ```
//!
//! Storing one timestamp per sample would double the data (8 bytes of `f64`
//! next to each 4-byte sample value per channel… per sample at 22 kHz:
//! 17.6 MB/s). Instead the ingest thread adds an **anchor** for a chunk only
//! when its first timestamp jumps away from the line through the last anchor
//! (a gap, a pause or seek of a replayed file, a restart), or once a second
//! to follow slow clock drift. A steady stream needs one anchor per second;
//! 20 s of history fit easily.
//!
//! **Jitter is smoothed, not anchored.** Sources stamp chunks when they
//! arrive (USB, Bluetooth, the network), so chunk timestamps scatter by a few
//! ms, in some recordings by ± 70 ms (amplifiers that deliver ≈ 100 ms
//! blocks). Anchoring at those raw times would move the newest samples back
//! and forth from frame to frame, and the whole view with them. So the
//! writer keeps one running estimate of the stream's offset
//! `timestamp − n / rate` (an exponential moving average over ≈ 10 s, as
//! `pandas.Series.ewm` would compute it, never reset), and the
//! once-a-second anchor sits on that line: the map follows clock drift and
//! offset updates smoothly while chunk jitter averages out. What counts as
//! a jump adapts to how much the stream's stamps scatter.
//!
//! Times are on **this machine's clock**: the source's timestamps plus the
//! clock offset LSL measures. So the time maps of different streams share
//! one axis, and markers (with their own per-event timestamps) line up.
//!
//! One writer (the ingest thread), any number of lock-free readers, like the
//! store: anchors are atomics, published by a counter with Release/Acquire.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Anchors kept per stream. At one per second plus one per gap, far more
/// than 20 s of history needs; 64 KB per stream.
const CAP: u64 = 4096;
/// Readers use only anchors at least this many places behind the writer's
/// slot, so a slow reader isn't lapped (that would need `MARGIN` new
/// anchors during one lookup).
const MARGIN: u64 = 64;

struct Shared {
    rate: f64,
    n: Box<[AtomicU64]>,
    /// `f64` bits of the anchor times.
    t: Box<[AtomicU64]>,
    /// Anchors written so far. Published with `Release`.
    count: AtomicU64,
}

/// The writing side. Lives on the ingest thread.
pub struct TimeWriter {
    shared: Arc<Shared>,
    /// Private copies: the last anchor and the count.
    last: Option<(u64, f64)>,
    count: u64,
    /// A chunk further off the line than this (seconds), or than
    /// [`JUMP_PEAKS`] × `peak`, is a jump: anchored at its own timestamp
    /// at once.
    jump: f64,
    /// The largest recent deviation from the line (seconds, decaying over
    /// [`PEAK_S`]): how much this stream's timestamps scatter.
    peak: f64,
    /// Seconds of data since the line was (re)started at a raw timestamp.
    age: f64,
    /// Samples after which a new anchor is set anyway (≈ 1 s).
    every: u64,
    /// The smoothed line: `t(n) = n / rate + offset` (seconds), and the
    /// index of the chunk it was last updated with.
    offset: f64,
    offset_n: u64,
}

/// Time constant of the line's smoothing, in seconds. Long, so the
/// average over many arrival blocks is steady; clock drift (tens of ppm)
/// still lags by well under a millisecond.
const SMOOTHING_S: f64 = 10.0;
/// The smoothing starts at this time constant after a (re)start and grows
/// with the data's age up to [`SMOOTHING_S`] (like a running mean that
/// turns into a moving average), so the first raw timestamp, which may be
/// tens of ms off, is averaged away within seconds.
const MIN_SMOOTHING_S: f64 = 0.25;
/// How fast the scatter's peak decays.
const PEAK_S: f64 = 5.0;
/// A deviation this many times the stream's recent peak scatter is a jump.
/// Some amplifiers stamp ≈ 100 ms blocks on arrival, so their chunks
/// scatter by ± 70 ms; a fixed threshold would re-anchor on every chunk.
const JUMP_PEAKS: f64 = 3.0;
/// The largest deviation counted into the peak (seconds): jumps are
/// recognised up from 3 × this at the most.
const PEAK_CAP_S: f64 = 0.1;

impl TimeWriter {
    /// A time map for a stream of nominal rate `rate` (Hz, > 0).
    ///
    /// # Panics
    /// If `rate` is not positive.
    pub fn new(rate: f64) -> TimeWriter {
        assert!(rate > 0.0, "time maps are for regular-rate streams");
        let zeros = || (0..CAP).map(|_| AtomicU64::new(0)).collect();
        TimeWriter {
            shared: Arc::new(Shared {
                rate,
                n: zeros(),
                t: zeros(),
                count: AtomicU64::new(0),
            }),
            last: None,
            count: 0,
            // Chunk jitter of a few ms is normal, tens of ms happen; a
            // missing sample of a slow stream (half a period) is a jump too.
            jump: (0.5 / rate).max(0.02),
            every: rate.ceil() as u64,
            peak: 0.0,
            age: 0.0,
            offset: 0.0,
            offset_n: 0,
        }
    }

    /// A reader for other threads.
    pub fn reader(&self) -> TimeMap {
        TimeMap {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Notes a chunk whose first sample has index `n` and time `t` (its
    /// timestamp plus the clock offset). Call for every chunk, in order.
    ///
    /// **Hot path:** no allocation; a few arithmetic operations per chunk.
    pub fn add_chunk(&mut self, n: u64, t: f64) {
        let rate = self.shared.rate;
        let raw_offset = t - n as f64 / rate;
        let Some((na, _)) = self.last else {
            self.offset = raw_offset;
            self.offset_n = n;
            self.anchor(n, t);
            return;
        };
        let deviation = raw_offset - self.offset;
        // Moving averages weighted by the time since the last chunk, so they
        // smooth over seconds whatever the chunk size.
        let dt = n.saturating_sub(self.offset_n) as f64 / rate;
        self.offset_n = n;
        // Judged against the scatter seen *before* this chunk; then the
        // chunk counts into it, jumps included (else the threshold could
        // never grow past its floor), capped so a long pause doesn't hide
        // the next gaps for long.
        let threshold = self.jump.max(JUMP_PEAKS * self.peak);
        let decay = (-dt / PEAK_S).exp();
        self.peak = (self.peak * decay).max(deviation.abs().min(PEAK_CAP_S));
        if deviation.abs() > threshold {
            // A real step (a gap, a pause, a restart): follow it at once.
            self.offset = raw_offset;
            self.age = 0.0;
            self.anchor(n, t);
            return;
        }
        self.age += dt;
        let tau = self.age.clamp(MIN_SMOOTHING_S, SMOOTHING_S);
        self.offset += (1.0 - (-dt / tau).exp()) * deviation;
        if n.saturating_sub(na) >= self.every {
            self.anchor(n, n as f64 / rate + self.offset);
        }
    }

    fn anchor(&mut self, n: u64, t: f64) {
        let sh = &*self.shared;
        let slot = (self.count % CAP) as usize;
        sh.n[slot].store(n, Ordering::Relaxed);
        sh.t[slot].store(t.to_bits(), Ordering::Relaxed);
        self.count += 1;
        // Publish: a reader that sees the new count sees the anchor too.
        sh.count.store(self.count, Ordering::Release);
        self.last = Some((n, t));
    }
}

/// Read access to a stream's time map, from any thread. Cheap to clone.
#[derive(Clone)]
pub struct TimeMap {
    shared: Arc<Shared>,
}

/// One anchor, as read.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    n: u64,
    t: f64,
}

impl TimeMap {
    /// The nominal rate the map extrapolates with.
    pub fn rate(&self) -> f64 {
        self.shared.rate
    }

    /// The usable anchors: absolute anchor numbers `lo..hi`.
    fn span(&self) -> (u64, u64) {
        let hi = self.shared.count.load(Ordering::Acquire);
        (hi.saturating_sub(CAP - MARGIN), hi)
    }

    fn anchor(&self, k: u64) -> Anchor {
        let slot = (k % CAP) as usize;
        Anchor {
            n: self.shared.n[slot].load(Ordering::Relaxed),
            t: f64::from_bits(self.shared.t[slot].load(Ordering::Relaxed)),
        }
    }

    /// Binary search: the last anchor in `lo..hi` for which `before` is
    /// true (anchors are in order), or `lo` if there is none.
    fn last_where(&self, lo: u64, hi: u64, before: impl Fn(Anchor) -> bool) -> u64 {
        let (mut a, mut b) = (lo, hi); // invariant: answer in a..b
        while b - a > 1 {
            let m = a + (b - a) / 2;
            if before(self.anchor(m)) { a = m } else { b = m }
        }
        a
    }

    /// Time of sample `n` on this machine's clock; `None` before the first
    /// chunk. Samples older than the oldest anchor are extrapolated.
    pub fn time_at(&self, n: u64) -> Option<f64> {
        let (lo, hi) = self.span();
        if hi == 0 {
            return None;
        }
        let k = self.last_where(lo, hi, |a| a.n <= n);
        let a = self.anchor(k);
        Some(a.t + (n as f64 - a.n as f64) / self.shared.rate)
    }

    /// The (fractional) sample index at time `t`; `None` before the first
    /// chunk. A time inside a gap (no samples were sent) maps to the first
    /// sample after the gap.
    pub fn index_at(&self, t: f64) -> Option<f64> {
        let (lo, hi) = self.span();
        if hi == 0 {
            return None;
        }
        let k = self.last_where(lo, hi, |a| a.t <= t);
        let a = self.anchor(k);
        let mut idx = a.n as f64 + (t - a.t) * self.shared.rate;
        if k + 1 < hi {
            idx = idx.min(self.anchor(k + 1).n as f64);
        }
        Some(idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;

    #[test]
    fn steady_stream_needs_one_anchor_per_second() {
        let mut w = TimeWriter::new(1_000.0);
        let r = w.reader();
        assert_eq!(r.time_at(0), None);
        // 10 s in chunks of 10 samples, with ±1 ms jitter on the stamps.
        for c in 0..1_000u64 {
            let jitter = if c % 2 == 0 { 0.001 } else { -0.001 };
            w.add_chunk(c * 10, 100.0 + c as f64 * 0.01 + jitter);
        }
        assert!((10..=12).contains(&w.count), "{} anchors", w.count);
        let t = r.time_at(5_000).expect("anchored");
        assert!((t - 105.0).abs() < 0.002, "{t}");
        let n = r.index_at(105.0).expect("anchored");
        assert!((n - 5_000.0).abs() < 2.0, "{n}");
    }

    /// A deterministic pseudo-random number in [−1, 1) (a tiny LCG, so the
    /// test needs no `rand` crate and always sees the same values).
    fn noise(state: &mut u64) -> f64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (*state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }

    #[test]
    fn chunk_jitter_does_not_move_the_newest_samples() {
        // 22 kHz in 10 ms chunks whose stamps scatter by ±15 ms (a jittery
        // recording), 0.5 ms behind the true time on average, 60 s long.
        let rate = 22_000.0;
        let mut w = TimeWriter::new(rate);
        let r = w.reader();
        let mut rng = 1;
        let truth = |n: u64| 50.0 + n as f64 / rate + 0.0005;
        let mut prev_newest: Option<f64> = None;
        let mut worst_step: f64 = 0.0;
        let mut worst_error: f64 = 0.0;
        for c in 0..6_000u64 {
            let n = c * 220;
            w.add_chunk(n, truth(n) + 0.015 * noise(&mut rng));
            // What the view's right edge would follow: the newest sample.
            let newest = r.time_at(n + 219).expect("anchored");
            if c > 500 {
                // From frame to frame it moves by the chunk's 10 ms, give
                // or take far less than a pixel (≈ 8 ms at a 10 s window).
                let step = newest - prev_newest.expect("set") - 0.01;
                worst_step = worst_step.max(step.abs());
                worst_error = worst_error.max((newest - truth(n + 219)).abs());
            }
            prev_newest = Some(newest);
        }
        assert!(
            worst_step < 0.001,
            "the newest sample moved by {worst_step} s"
        );
        assert!(worst_error < 0.003, "off the true time by {worst_error} s");
        assert!(w.count <= 62, "{} anchors", w.count);
    }

    #[test]
    fn block_stamped_amplifiers_do_not_jitter_but_pauses_are_followed() {
        // Like the AO stream of a real recording: 22 kHz, delivered in
        // ≈ 106 ms blocks whose samples all carry the block's arrival time;
        // pulled in chunks of up to 2200 samples. Deviations: ± 100 ms.
        let rate = 22_000.0;
        let mut w = TimeWriter::new(rate);
        let r = w.reader();
        let block = 2_332u64;
        let mut n = 0u64;
        let mut newest = Vec::new();
        for b in 0..600u64 {
            let arrival = 50.0 + ((b + 1) * block) as f64 / rate + 0.002 * (b % 3) as f64;
            let mut left = block;
            while left > 0 {
                let chunk = left.min(2_200);
                w.add_chunk(n, arrival);
                n += chunk;
                left -= chunk;
                newest.push(r.time_at(n - 1).expect("anchored"));
            }
        }
        // After settling, the newest sample's time only ever moves by what
        // arrived (≤ one block), never back and forth by tens of ms.
        let settled = &newest[newest.len() / 2..];
        let worst_back = settled
            .windows(2)
            .map(|p| p[0] - p[1])
            .fold(0.0f64, f64::max);
        assert!(worst_back < 0.002, "stepped back by {worst_back} s");
        let anchors = w.count;
        assert!(anchors <= 64, "{anchors} anchors in 63 s");
        // A 2 s pause (a paused playback) is still followed at once.
        let t_after = 50.0 + n as f64 / rate + 2.0;
        w.add_chunk(n, t_after);
        assert_eq!(r.time_at(n), Some(t_after));
    }

    #[test]
    fn slow_drift_is_followed() {
        // The source's clock runs 50 ppm fast: after 100 s, 5 ms ahead.
        let mut w = TimeWriter::new(1_000.0);
        let r = w.reader();
        // The smoothing path is on the ingest thread: no allocation.
        assert_no_alloc(|| {
            for c in 0..10_000u64 {
                w.add_chunk(c * 10, c as f64 * 0.01 * (1.0 + 50e-6));
            }
        });
        let t = r.time_at(99_990).expect("anchored");
        assert!((t - 99.99 * (1.0 + 50e-6)).abs() < 0.001, "{t}");
    }

    #[test]
    fn gaps_get_their_own_anchor() {
        let mut w = TimeWriter::new(100.0);
        let r = w.reader();
        w.add_chunk(0, 10.0); // samples 0..50 at 10.0 … 10.49
        w.add_chunk(50, 10.5);
        // The source paused for 2 s: sample 100 is at 13.0, not 11.0.
        w.add_chunk(100, 13.0);
        assert_eq!(r.time_at(99), Some(10.99));
        assert_eq!(r.time_at(100), Some(13.0));
        assert_eq!(r.time_at(150), Some(13.5));
        // Inside the gap: the first sample after it.
        assert_eq!(r.index_at(12.0), Some(100.0));
        assert_eq!(r.index_at(10.25), Some(25.0));
        // Before the first anchor: extrapolated.
        assert_eq!(r.index_at(9.0), Some(-100.0));
    }

    #[test]
    fn wraps_and_does_not_allocate() {
        let mut w = TimeWriter::new(10.0);
        let r = w.reader();
        w.add_chunk(0, 0.0);
        assert_no_alloc(|| {
            // Every chunk is a jump: one anchor each, wrapping the ring.
            for k in 1..3 * CAP {
                w.add_chunk(k * 10, k as f64 * 2.0);
            }
        });
        let k = 3 * CAP - 1;
        assert_eq!(r.time_at(k * 10 + 5), Some(k as f64 * 2.0 + 0.5));
        assert_eq!(r.index_at(k as f64 * 2.0), Some((k * 10) as f64));
    }
}

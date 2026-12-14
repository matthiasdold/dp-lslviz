//! Sample index ↔ time for a regular-rate stream, from sparse anchors.
//!
//! ```text
//! anchor k:  (n_k, t_k)        t(n) = t_k + (n − n_k) / rate   for n_k ≤ n < n_{k+1}
//! ```
//!
//! Storing one timestamp per sample would double the data (8 bytes of `f64`
//! next to each 4-byte sample value per channel… per sample at 22 kHz:
//! 17.6 MB/s). Instead the ingest thread adds an **anchor** for a chunk only
//! when its first timestamp disagrees with the line through the last anchor
//! (a gap, a jump, a restart), or once a second to follow slow clock drift.
//! A steady stream needs one anchor per second; 20 s of history fit easily.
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
    /// Seconds a chunk may be off the line before it gets its own anchor.
    tolerance: f64,
    /// Samples after which a new anchor is set anyway (≈ 1 s).
    every: u64,
}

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
            // Jitter of a few ms is normal (sources stamp chunks with their
            // own clock reads); 1 px at a 10 s window is ≈ 8 ms.
            tolerance: (2.0 / rate).max(0.005),
            every: rate.ceil() as u64,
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
    /// **Hot path:** no allocation; usually just one comparison.
    pub fn add_chunk(&mut self, n: u64, t: f64) {
        let needed = match self.last {
            None => true,
            Some((na, ta)) => {
                let predicted = ta + (n.saturating_sub(na)) as f64 / self.shared.rate;
                (t - predicted).abs() > self.tolerance || n.saturating_sub(na) >= self.every
            }
        };
        if !needed {
            return;
        }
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

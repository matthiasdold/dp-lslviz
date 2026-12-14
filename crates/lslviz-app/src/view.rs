//! What a live trace view shows, independent of how it is drawn.
//!
//! The screen is divided into columns, one per physical pixel. Column `c`
//! of a view covers the samples `c·spc … (c+1)·spc` (`spc`: samples per
//! column). Column numbers are absolute, counted from the stream's first
//! sample, so when new data arrives the view moves by whole columns and the
//! boundaries never shift: no shimmering while scrolling.
//!
//! For each channel and column we take the min/max from the store's pyramid
//! (`Reader::columns`) and draw a vertical span from min to max. The spans of
//! neighbouring columns are stretched to touch each other, so a steep edge
//! stays one connected line.

use lslviz_core::{MinMax, Reader};

/// The columns a view shows: `first .. first + count`, ending at the last
/// column completed before sample `end` (the newest sample when live, the
/// newest at the moment of freezing minus the pan when frozen).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveWindow {
    pub first: u64,
    pub count: usize,
    /// Samples per column (≥ 1: zooming in further needs line drawing between
    /// samples, which comes with the GPU renderer in M6).
    pub spc: f64,
}

impl LiveWindow {
    /// The view of the `window_s` seconds before sample `end` over `count`
    /// columns, at `rate` Hz.
    pub fn new(end: u64, rate: f64, window_s: f64, count: usize) -> LiveWindow {
        let spc = (window_s * rate / count.max(1) as f64).max(1.0);
        let newest = (end as f64 / spc).floor() as u64; // columns completed
        LiveWindow {
            first: newest.saturating_sub(count as u64),
            count,
            spc,
        }
    }

    /// Seconds shown, after the `spc ≥ 1` limit.
    pub fn seconds(&self, rate: f64) -> f64 {
        self.count as f64 * self.spc / rate
    }
}

/// Min/max spans per channel and column, in signal units. Buffers are kept
/// between frames, so after the first frame [`Traces::compute`] does not
/// allocate (as long as the size stays the same).
#[derive(Default)]
pub struct Traces {
    columns: usize,
    channels: usize,
    /// `channels × columns` spans `[lo, hi]`; `[NAN, NAN]` where there is no data.
    spans: Vec<[f32; 2]>,
    scratch: Vec<MinMax>,
    /// Per-channel ranges for [`Traces::typical_range`] (kept to avoid
    /// allocating every frame).
    ranges: Vec<f32>,
}

impl Traces {
    /// Fills the spans of the store channels `channels` (in that order: the
    /// lanes on screen) for the window `w`.
    ///
    /// **Hot path** (every frame): no allocation after the first call, as
    /// long as the number of lanes and columns doesn't grow.
    pub fn compute(&mut self, reader: &Reader, channels: &[usize], w: &LiveWindow) {
        self.columns = w.count;
        self.channels = channels.len();
        self.spans.resize(self.channels * w.count, [f32::NAN; 2]);
        self.scratch.resize(w.count, MinMax::EMPTY);
        for (&ch, out) in channels
            .iter()
            .zip(self.spans.chunks_exact_mut(w.count.max(1)))
        {
            reader.columns(ch, w.first, w.spc, &mut self.scratch);
            connect(&self.scratch, out);
        }
    }

    /// The spans of the `i`-th computed channel.
    pub fn channel(&self, i: usize) -> &[[f32; 2]] {
        &self.spans[i * self.columns..(i + 1) * self.columns]
    }

    /// Middle of a channel's visible range: the value drawn on its baseline.
    /// (The mean of the span midpoints; signals with a DC offset stay
    /// centred until filters arrive in M9.)
    pub fn center(&self, i: usize) -> f32 {
        let (sum, n) = self
            .channel(i)
            .iter()
            .filter(|s| !s[0].is_nan())
            .fold((0.0f64, 0u32), |(sum, n), s| {
                (sum + f64::from(s[0] + s[1]) * 0.5, n + 1)
            });
        if n == 0 {
            0.0
        } else {
            (sum / f64::from(n)) as f32
        }
    }

    /// Peak-to-peak range (max − min) of the `i`-th computed channel over
    /// the window. `None` without data or for a flat line.
    pub fn range(&self, i: usize) -> Option<f32> {
        let (lo, hi) = self
            .channel(i)
            .iter()
            .filter(|s| !s[0].is_nan())
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), s| {
                (lo.min(s[0]), hi.max(s[1]))
            });
        (hi > lo).then_some(hi - lo)
    }

    /// A typical peak-to-peak range: the median over channels of
    /// [`Traces::range`]. Used for automatic scaling. `None` without data.
    pub fn typical_range(&mut self) -> Option<f32> {
        // Take the buffer out of `self` while `self.range` borrows `self`
        // (two borrows of one struct at once are not allowed), then put it
        // back. `std::mem::take` leaves an empty `Vec` behind, which does
        // not allocate.
        let mut ranges = std::mem::take(&mut self.ranges);
        ranges.clear();
        ranges.extend((0..self.channels).filter_map(|i| self.range(i)));
        ranges.sort_unstable_by(f32::total_cmp);
        let median = ranges.get(ranges.len() / 2).copied();
        self.ranges = ranges;
        median
    }
}

/// Copies min/max columns into spans, stretching each span to touch the
/// previous one, so the trace has no breaks on steep edges.
fn connect(cols: &[MinMax], out: &mut [[f32; 2]]) {
    let mut prev: Option<MinMax> = None;
    for (c, o) in cols.iter().zip(out.iter_mut()) {
        if c.is_empty() {
            *o = [f32::NAN; 2];
            prev = None;
            continue;
        }
        let (mut lo, mut hi) = (c.min, c.max);
        if let Some(p) = prev {
            lo = lo.min(p.max);
            hi = hi.max(p.min);
        }
        *o = [lo, hi];
        prev = Some(*c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_core::Writer;
    use lslviz_testutil::assert_no_alloc;

    #[test]
    fn live_window_ends_at_newest_complete_column() {
        // 1 kHz, 2 s over 100 columns: 20 samples per column.
        let w = LiveWindow::new(1_000, 1_000.0, 2.0, 100);
        assert_eq!((w.first, w.count, w.spc), (0, 100, 20.0));
        let w = LiveWindow::new(10_019, 1_000.0, 2.0, 100);
        assert_eq!(w.first, 500 - 100, "column 500 is not complete yet");
        assert_eq!(LiveWindow::new(10_020, 1_000.0, 2.0, 100).first, 401);
        // Zoomed in beyond one sample per column: limited to spc = 1.
        let w = LiveWindow::new(5_000, 1_000.0, 0.01, 100);
        assert_eq!(w.spc, 1.0);
        assert!((w.seconds(1_000.0) - 0.1).abs() < 1e-12);
    }

    #[test]
    fn spans_connect_steep_edges_and_mark_gaps() {
        let cols = [
            MinMax { min: 0.0, max: 1.0 },
            MinMax {
                min: 9.0,
                max: 10.0,
            }, // jump up
            MinMax::EMPTY,
            MinMax {
                min: -5.0,
                max: -4.0,
            }, // after a gap: not connected
            MinMax {
                min: -9.0,
                max: -8.0,
            }, // jump down
        ];
        let mut out = [[0.0f32; 2]; 5];
        connect(&cols, &mut out);
        assert_eq!(out[0], [0.0, 1.0]);
        assert_eq!(out[1], [1.0, 10.0]);
        assert!(out[2][0].is_nan());
        assert_eq!(out[3], [-5.0, -4.0]);
        assert_eq!(out[4], [-9.0, -5.0]);
    }

    #[test]
    fn traces_from_a_store_without_allocating() {
        let (c, n) = (4, 30_000usize);
        let mut w = Writer::new(c, n);
        // Channel k: a ramp 0..1 per 1000 samples, plus offset 10·k.
        let data: Vec<f32> = (0..n)
            .flat_map(|i| (0..c).map(move |k| (i % 1000) as f32 / 1000.0 + 10.0 * k as f32))
            .collect();
        w.push_interleaved(&data);
        let reader = w.reader();
        let win = LiveWindow::new(reader.written(), 1_000.0, 10.0, 500);
        let mut t = Traces::default();
        let lanes = [1, 2, 3];
        t.compute(&reader, &lanes, &win); // first call sizes the buffers
        t.typical_range();
        assert_no_alloc(|| {
            t.compute(&reader, &lanes, &win);
            t.typical_range();
        });
        assert_eq!(t.channels, 3);
        let center = t.center(0);
        assert!((center - 10.5).abs() < 0.05, "{center}");
        let range = t.typical_range().unwrap();
        assert!((range - 1.0).abs() < 0.01, "{range}");
        assert!(t.channel(2).iter().all(|s| s[0] >= 30.0 && s[1] < 31.0));

        // Any subset, in any order (hidden channels, scrolled lanes).
        t.compute(&reader, &[3, 0], &win);
        assert!(
            t.channel(0).iter().all(|s| s[0] >= 30.0),
            "lane 0 = channel 3"
        );
        assert!(
            t.channel(1).iter().all(|s| s[1] < 1.0),
            "lane 1 = channel 0"
        );
    }
}

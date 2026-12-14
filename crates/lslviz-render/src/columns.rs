//! The column cache of one view: min/max spans per channel and pixel
//! column, kept between frames so each frame only computes the columns
//! that are new.
//!
//! The screen is divided into columns, one per physical pixel. Column `c`
//! covers the samples `c·spc … (c+1)·spc` (`spc`: samples per column; the
//! exact boundaries are [`Reader::column_start`]). Column numbers are
//! **absolute**, counted from the stream's first sample, so when new data
//! arrives the view moves by whole columns, the boundaries never shift, and a
//! column once computed never changes.
//!
//! The cache is a ring of `count` columns (the width of the view), for all
//! channels of the stream:
//!
//! ```text
//! slot:      0    1    2    3    4    5        absolute column c lives in slot c % count
//! column:   36   37   38   33   34   35        window 33..39: slot 3 is the oldest
//!                     ▲ newest
//! ```
//!
//! Scrolling by `k` columns overwrites the `k` oldest slots and leaves the
//! rest alone. A window may end beyond the newest sample (a stream that lags
//! behind the shared time axis): its newest columns are then incomplete and
//! are recomputed on the next update until their data has arrived. Panning back works the same way at the other end. Only a
//! change of zoom (`spc`), width (`count`) or data source refills the whole
//! ring. The GPU keeps a copy of the ring in a texture and gets only the
//! changed columns ([`ColumnCache::changed`]).
//!
//! Neighbouring spans are stretched to touch each other, so a steep edge
//! stays one connected line instead of two separate dots. Not in **line
//! mode** ([`LiveWindow::lines`]: one sample per column), where each column
//! keeps its sample's value and the renderer draws lines between them.

use std::ops::Range;

use lslviz_core::{MinMax, Reader};

/// The columns a view shows: `first .. first + count`, ending at the last
/// column completed before sample `end` (the newest sample when live, the
/// newest at the moment of freezing minus the pan when frozen).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveWindow {
    pub first: u64,
    pub count: usize,
    /// Samples per column, ≥ 1. Zoomed in further, the window has fewer
    /// columns than pixels (one per sample) and is drawn in line mode.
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

    /// The absolute columns shown.
    pub fn columns(&self) -> Range<u64> {
        self.first..self.first + self.count as u64
    }

    /// Line mode: one sample per column, drawn as lines from sample to
    /// sample instead of min/max spans.
    pub fn lines(&self) -> bool {
        self.spc <= 1.0
    }
}

/// See the module documentation. Starts empty; all buffers grow on the
/// first [`ColumnCache::update`] and are reused after that.
#[derive(Default)]
pub struct ColumnCache {
    /// [`Reader::id`] of the store the columns came from (0: none yet).
    source: u64,
    channels: usize,
    /// Ring length = the window's column count.
    cap: usize,
    spc: f64,
    /// Absolute columns held (= the last window).
    valid: Range<u64>,
    /// Columns below this were complete when computed; the ones above are
    /// computed again on the next update.
    complete: u64,
    /// `channels × cap` min/max per column, as queried (not stretched).
    raw: Vec<MinMax>,
    /// `channels × cap` spans `[lo, hi]`, stretched to touch the previous
    /// column; `[NAN, NAN]` where there is no data.
    spans: Vec<[f32; 2]>,
    /// Columns whose spans changed in the last update: panned-in, new, and
    /// rewritten ones.
    changed: [Range<u64>; 3],
    /// The store's rewrite generation and how far its rewrite had got when
    /// last looked at (see `Reader::rewrites`).
    rewrite_gen: u64,
    rewrite_seen: u64,
    /// Scratch space, kept to avoid allocating.
    scratch: Vec<MinMax>,
    ranges: Vec<f32>,
}

impl ColumnCache {
    /// Brings the cache to window `win` of `reader`'s store, computing only
    /// columns it doesn't hold yet.
    ///
    /// **Hot path** (every frame): no allocation once the buffers have grown
    /// to the view's size.
    pub fn update(&mut self, reader: &Reader, win: &LiveWindow) {
        self.changed = [0..0, 0..0, 0..0];
        if win.count == 0 {
            self.valid = 0..0;
            return;
        }
        if reader.id() != self.source
            || reader.channels() != self.channels
            || win.count != self.cap
            || win.spc != self.spc
        {
            self.source = reader.id();
            self.channels = reader.channels();
            self.cap = win.count;
            self.spc = win.spc;
            let n = self.channels * self.cap;
            // `clear` + `resize` refills without allocating when the
            // capacity is already large enough.
            self.raw.clear();
            self.raw.resize(n, MinMax::EMPTY);
            self.spans.clear();
            self.spans.resize(n, [f32::NAN; 2]);
            self.valid = 0..0;
            // A fresh fill reads the current data: no rewrite to catch up.
            let rw = reader.rewrites();
            self.rewrite_gen = rw.generation;
            self.rewrite_seen = rw.done.end;
        }
        // Samples rewritten since the last update (a filter change re-filters
        // the history, M9). Read before querying, so nothing is missed.
        let rw = reader.rewrites();
        if rw.generation != self.rewrite_gen {
            self.rewrite_gen = rw.generation;
            self.rewrite_seen = rw.done.start;
        }
        let rewritten = self.rewrite_seen.max(rw.done.start)..rw.done.end;
        self.rewrite_seen = rw.done.end;

        let want = win.columns();
        // Incomplete columns are not kept: they are computed again.
        let held_end = self.valid.end.min(self.complete);
        let keep = self.valid.start.max(want.start)..held_end.min(want.end);
        self.valid = want.clone();
        // Column c is complete once all its samples are written; `⌊written
        // / spc⌋` is a safe bound (snapped column starts are never later).
        self.complete = (reader.written() as f64 / win.spc).floor() as u64;
        if keep.is_empty() {
            self.fill(reader, want.clone(), want.end);
            self.changed[0] = want;
            return;
        }
        let (left, right) = (want.start..keep.start, keep.end..want.end);
        if !left.is_empty() {
            // Panned back: the first kept column gets a new left neighbour,
            // so its span is stretched again too.
            self.fill(reader, left.clone(), keep.start + 1);
            self.changed[0] = left.start..keep.start + 1;
        }
        if !right.is_empty() {
            self.fill(reader, right.clone(), right.end);
            self.changed[1] = right;
        }
        if rewritten.start < rewritten.end {
            // Columns overlapping the rewritten samples (one more on each
            // side: column edges are snapped), among the ones kept.
            let first = (rewritten.start as f64 / win.spc).floor() as u64;
            let last = (rewritten.end as f64 / win.spc).ceil() as u64 + 1;
            let redo = first.saturating_sub(1).max(keep.start)..last.min(keep.end);
            if !redo.is_empty() {
                // The next column's span is stretched towards these.
                let span_end = (redo.end + 1).min(want.end);
                self.fill(reader, redo.clone(), span_end);
                self.changed[2] = redo.start..span_end;
            }
        }
    }

    /// Queries the columns `cols` and recomputes the spans of
    /// `cols.start..span_end` (`span_end ≥ cols.end`).
    fn fill(&mut self, reader: &Reader, cols: Range<u64>, span_end: u64) {
        let k = (cols.end - cols.start) as usize;
        if self.scratch.len() < k {
            self.scratch.resize(k, MinMax::EMPTY);
        }
        let cap = self.cap;
        for ch in 0..self.channels {
            let base = ch * cap;
            reader.columns(ch, cols.start, self.spc, &mut self.scratch[..k]);
            let mut s = slot(cols.start, cap);
            for &mm in &self.scratch[..k] {
                self.raw[base + s] = mm;
                s += 1;
                if s == cap {
                    s = 0;
                }
            }
            let mut s = slot(cols.start, cap);
            for c in cols.start..span_end {
                let prev = if c > self.valid.start {
                    self.raw[base + if s == 0 { cap - 1 } else { s - 1 }]
                } else {
                    MinMax::EMPTY
                };
                self.spans[base + s] = if self.spc <= 1.0 {
                    connect(self.raw[base + s], MinMax::EMPTY) // line mode: as is
                } else {
                    connect(self.raw[base + s], prev)
                };
                s += 1;
                if s == cap {
                    s = 0;
                }
            }
        }
    }

    /// Number of channels held.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Ring length: the window's column count.
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// The absolute columns held.
    pub fn valid(&self) -> Range<u64> {
        self.valid.clone()
    }

    /// Columns whose spans changed in the last [`ColumnCache::update`]: what
    /// the GPU copy needs. Empty ranges where nothing changed.
    pub fn changed(&self) -> [Range<u64>; 3] {
        self.changed.clone()
    }

    /// The ring slot of absolute column `c`.
    pub fn slot(&self, c: u64) -> usize {
        slot(c, self.cap)
    }

    /// The span of channel `ch` in the `k`-th column of the window (0 =
    /// oldest). `[NAN, NAN]` where there is no data.
    pub fn span(&self, ch: usize, k: usize) -> [f32; 2] {
        self.spans[ch * self.cap + self.slot(self.valid.start + k as u64)]
    }

    /// All spans of channel `ch`, in **slot** order (not time order).
    pub fn channel(&self, ch: usize) -> &[[f32; 2]] {
        &self.spans[ch * self.cap..(ch + 1) * self.cap]
    }

    /// Middle of a channel's visible range: the value drawn on its baseline.
    /// (The mean of the span midpoints; signals with a DC offset stay
    /// centred.)
    pub fn center(&self, ch: usize) -> f32 {
        let (sum, n) = self
            .channel(ch)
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

    /// Peak-to-peak range (max − min) of channel `ch` over the window.
    /// `None` without data or for a flat line.
    pub fn range(&self, ch: usize) -> Option<f32> {
        let (lo, hi) = self
            .channel(ch)
            .iter()
            .filter(|s| !s[0].is_nan())
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), s| {
                (lo.min(s[0]), hi.max(s[1]))
            });
        (hi > lo).then_some(hi - lo)
    }

    /// A typical peak-to-peak range: the median over `channels` of
    /// [`ColumnCache::range`]. Used for automatic scaling. `None` without
    /// data. Doesn't allocate once its buffer has grown.
    pub fn typical_range(&mut self, channels: &[usize]) -> Option<f32> {
        // Take the buffer out of `self` while `self.range` borrows `self`
        // (two borrows of one struct at once are not allowed), then put it
        // back. `std::mem::take` leaves an empty `Vec` behind, which does
        // not allocate.
        let mut ranges = std::mem::take(&mut self.ranges);
        ranges.clear();
        ranges.extend(channels.iter().filter_map(|&ch| self.range(ch)));
        ranges.sort_unstable_by(f32::total_cmp);
        let median = ranges.get(ranges.len() / 2).copied();
        self.ranges = ranges;
        median
    }
}

#[inline]
fn slot(c: u64, cap: usize) -> usize {
    (c % cap as u64) as usize
}

/// Column `c` as a span, stretched to touch the previous column `prev`, so
/// the trace has no breaks on steep edges.
#[inline]
fn connect(c: MinMax, prev: MinMax) -> [f32; 2] {
    if c.is_empty() {
        return [f32::NAN; 2];
    }
    if prev.is_empty() {
        return [c.min, c.max];
    }
    [c.min.min(prev.max), c.max.max(prev.min)]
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
        let mm = |min, max| MinMax { min, max };
        assert_eq!(connect(mm(0.0, 1.0), MinMax::EMPTY), [0.0, 1.0]);
        assert_eq!(connect(mm(9.0, 10.0), mm(0.0, 1.0)), [1.0, 10.0], "jump up");
        assert_eq!(
            connect(mm(-9.0, -8.0), mm(-5.0, -4.0)),
            [-9.0, -5.0],
            "jump down"
        );
        assert!(connect(MinMax::EMPTY, mm(0.0, 1.0))[0].is_nan(), "gap");
    }

    /// A store with 3 channels of pseudo-random data and `n` samples.
    fn store(n: usize) -> Writer {
        let mut w = Writer::new(3, 50_000);
        let mut x = 1u32;
        let data: Vec<f32> = (0..n * 3)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 8) as f32 / 65_536.0 - 128.0
            })
            .collect();
        w.push_interleaved(&data);
        w
    }

    /// The spans a fresh, complete computation gives (the reference).
    fn reference(reader: &Reader, win: &LiveWindow, ch: usize) -> Vec<[f32; 2]> {
        let mut cols = vec![MinMax::EMPTY; win.count];
        reader.columns(ch, win.first, win.spc, &mut cols);
        let mut prev = MinMax::EMPTY;
        cols.iter()
            .map(|&c| {
                let s = connect(c, prev);
                prev = c;
                s
            })
            .collect()
    }

    fn assert_matches_reference(cache: &ColumnCache, reader: &Reader, win: &LiveWindow) {
        assert_eq!(cache.valid(), win.columns());
        for ch in 0..3 {
            let want = reference(reader, win, ch);
            // Column 0 may still be stretched towards a neighbour that has
            // scrolled out of the window (invisible; not worth an upload).
            for (k, w) in want.iter().enumerate().skip(1) {
                let got = cache.span(ch, k);
                // Bit-exact, NaN included (both sides compute the same).
                assert_eq!(
                    got.map(f32::to_bits),
                    w.map(f32::to_bits),
                    "ch {ch} column {k} of {win:?}"
                );
            }
        }
    }

    #[test]
    fn scrolling_and_panning_compute_only_new_columns() {
        let w = store(40_000);
        let r = w.reader();
        let mut cache = ColumnCache::default();
        let mut win = LiveWindow {
            first: 1_000,
            count: 300,
            spc: 7.3,
        };
        cache.update(&r, &win);
        assert_eq!(
            cache.changed(),
            [1_000..1_300, 0..0, 0..0],
            "first fill: all"
        );
        assert_matches_reference(&cache, &r, &win);

        // Scroll forward by 3 columns: only those are computed.
        win.first += 3;
        cache.update(&r, &win);
        assert_eq!(cache.changed(), [0..0, 1_300..1_303, 0..0]);
        assert_matches_reference(&cache, &r, &win);

        // Pan back by 10: 10 new columns plus the old first one, whose
        // left neighbour is new.
        win.first -= 10;
        cache.update(&r, &win);
        assert_eq!(cache.changed(), [993..1_004, 0..0, 0..0]);
        assert_matches_reference(&cache, &r, &win);

        // Many steps of irregular size, wrapping the ring several times.
        for step in [1, 2, 299, 5, 17, 300, 450, 1, 64] {
            win.first += step;
            cache.update(&r, &win);
            assert_matches_reference(&cache, &r, &win);
        }

        // A jump beyond the window refills everything.
        win.first += 5_000;
        cache.update(&r, &win);
        assert_eq!(cache.changed()[0], win.columns());
        assert_matches_reference(&cache, &r, &win);
    }

    #[test]
    fn rewritten_history_is_computed_again() {
        let mut w = store(40_000);
        let r = w.reader();
        let mut cache = ColumnCache::default();
        let win = LiveWindow {
            first: 1_000,
            count: 300,
            spc: 7.3,
        };
        cache.update(&r, &win);
        // A re-filter overwrites samples 8 000.. (columns ≈ 1 095..) in
        // slices: each update recomputes only the columns of the new slice.
        w.begin_rewrite(8_000);
        let slice = vec![500.0f32; 300 * 3];
        for k in 0..3u64 {
            let at = 8_000 + k * 300;
            w.rewrite_interleaved(at, &slice);
            cache.update(&r, &win);
            let redo = cache.changed()[2].clone();
            assert!(redo.start as f64 * 7.3 <= at as f64, "{redo:?}");
            assert!(redo.end as f64 * 7.3 >= (at + 300) as f64, "{redo:?}");
            assert!(redo.end - redo.start <= 300 / 7 + 4, "{redo:?}");
            assert_matches_reference(&cache, &r, &win);
        }
        cache.update(&r, &win);
        assert_eq!(cache.changed(), [0..0, 0..0, 0..0], "nothing new");
        // Updating the cache doesn't allocate, rewrites included.
        w.rewrite_interleaved(8_900, &slice);
        assert_no_alloc(|| cache.update(&r, &win));
        assert_matches_reference(&cache, &r, &win);
    }

    #[test]
    fn line_mode_keeps_the_samples() {
        let w = store(1_000);
        let r = w.reader();
        let win = LiveWindow {
            first: 500,
            count: 100,
            spc: 1.0,
        };
        assert!(win.lines());
        let mut cache = ColumnCache::default();
        cache.update(&r, &win);
        let mut x = [0.0f32; 100];
        assert!(r.read(2, 500, &mut x));
        for (k, &v) in x.iter().enumerate() {
            assert_eq!(cache.span(2, k), [v, v], "column {k} = sample {}", 500 + k);
        }
    }

    #[test]
    fn incomplete_columns_are_computed_again() {
        let mut w = Writer::new(3, 50_000);
        w.push_interleaved(&vec![1.0f32; 3 * 1_005]);
        let r = w.reader();
        // The window ends at column 110 (sample 1_100), but only 1_005
        // samples exist: columns 100 (partly) to 109 are incomplete.
        let win = LiveWindow {
            first: 10,
            count: 100,
            spc: 10.0,
        };
        let mut cache = ColumnCache::default();
        cache.update(&r, &win);
        assert!(cache.span(0, 99)[0].is_nan(), "column 109: no data yet");
        w.push_interleaved(&vec![2.0f32; 3 * 200]);
        cache.update(&r, &win); // same window, more data
        assert_eq!(
            cache.changed(),
            [0..0, 100..110, 0..0],
            "the incomplete ones"
        );
        assert_eq!(cache.span(0, 99), [2.0, 2.0]);
        assert_matches_reference(&cache, &r, &win);
    }

    #[test]
    fn zoom_width_and_source_changes_refill() {
        let (a, b) = (store(30_000), store(30_000));
        let mut cache = ColumnCache::default();
        let mut win = LiveWindow {
            first: 100,
            count: 200,
            spc: 10.0,
        };
        cache.update(&a.reader(), &win);
        win.spc = 12.0; // zoom
        cache.update(&a.reader(), &win);
        assert_eq!(cache.changed()[0], win.columns());
        assert_matches_reference(&cache, &a.reader(), &win);
        win.count = 150; // narrower tile
        cache.update(&a.reader(), &win);
        assert_eq!(cache.cap(), 150);
        assert_matches_reference(&cache, &a.reader(), &win);
        // Same window, other store (e.g. the raw plane): all new.
        cache.update(&b.reader(), &win);
        assert_eq!(cache.changed()[0], win.columns());
        assert_matches_reference(&cache, &b.reader(), &win);
    }

    #[test]
    fn statistics_and_live_updates_do_not_allocate() {
        let mut w = Writer::new(4, 30_000);
        let r = w.reader();
        // Channel k: a ramp 0..1 per 1000 samples, plus offset 10·k.
        let chunk = |from: usize, n: usize| -> Vec<f32> {
            (from..from + n)
                .flat_map(|i| (0..4).map(move |k| (i % 1000) as f32 / 1000.0 + 10.0 * k as f32))
                .collect()
        };
        w.push_interleaved(&chunk(0, 20_000));
        let next = chunk(20_000, 10_000);
        let mut cache = ColumnCache::default();
        let lanes = [1, 2, 3];
        let win = |r: &Reader| LiveWindow::new(r.written(), 1_000.0, 10.0, 500);
        cache.update(&r, &win(&r)); // first call sizes the buffers
        cache.typical_range(&lanes);
        assert_no_alloc(|| {
            for c in next.chunks(4 * 100) {
                w.push_interleaved(c); // live data: the window scrolls
                cache.update(&r, &win(&r));
                cache.typical_range(&lanes);
            }
        });
        let center = cache.center(1);
        assert!((center - 10.5).abs() < 0.05, "{center}");
        let range = cache.typical_range(&lanes).expect("data");
        assert!((range - 1.0).abs() < 0.01, "{range}");
        assert!(cache.channel(3).iter().all(|s| s[0] >= 30.0 && s[1] < 31.0));
    }
}

//! Min/max queries over the store: what the renderer asks for every frame.
//!
//! A range is answered from the coarsest pyramid level that fits, plus a few
//! finer blocks and raw samples at its two edges:
//!
//! ```text
//! samples  a ·······|=======|=======|=======|=======|···· b
//!          raw edge  level-k blocks (≤ 3 per level per edge) raw edge
//! ```
//!
//! So a range costs at most ~30 raw samples plus ~6 blocks per level,
//! however long it is: about 100 loads for 20 s of 22 kHz data instead of
//! 440 000.

use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::MinMax;
use crate::store::{BLOCK, FANOUT, Level, Reader};

impl Reader {
    /// Min and max of channel `ch` over the sample range `range`, clipped to
    /// what is [`readable`](Reader::readable). Empty if nothing is left.
    ///
    /// If the writer laps this reader during the query, the overwritten
    /// oldest part is dropped and the rest is queried again.
    pub fn min_max(&self, ch: usize, range: Range<u64>) -> MinMax {
        loop {
            let view = ChannelView::new(self, ch);
            let a = range.start.max(view.readable.start);
            let b = range.end.min(view.readable.end);
            let mm = view.range_min_max(a, b);
            let intact = self.oldest_intact();
            if a >= intact {
                return mm;
            }
            // Lapped: try again on the newer state (the writer only moves
            // forward, so this ends; `a` will no longer be overwritten).
            if intact >= b {
                return MinMax::EMPTY;
            }
        }
    }

    /// First sample of absolute column `c` at `spc` samples per column.
    ///
    /// That is `⌊c·spc⌋`, rounded down to a multiple of the largest pyramid
    /// block `g` with `4·g ≤ spc` (no rounding below 64 samples per column).
    /// Rounding moves a boundary by less than a quarter column, which is
    /// invisible, but lets a column be answered from the small pyramid arrays
    /// alone instead of reading raw samples at both edges, which are cache
    /// misses in the big ring. Columns stay contiguous and non-overlapping,
    /// so every sample (and every peak) lands in exactly one column.
    pub fn column_start(&self, c: u64, spc: f64) -> u64 {
        column_start(c, spc) & !(snap(spc, self.shared.levels.len()) - 1)
    }

    /// Reduces channel `ch` to one min/max pair per output column.
    ///
    /// Column `c` (an absolute column number) covers the samples
    /// [`column_start(c)`](Reader::column_start) `..` `column_start(c + 1)`,
    /// with `spc` = samples per column. Columns are aligned to absolute sample
    /// indices, so while the view scrolls at a constant zoom a column always
    /// covers the same samples: no shimmering, and old columns never need
    /// recomputing.
    ///
    /// `out[i]` receives column `first_col + i`. Columns outside the readable
    /// range (or with no samples, when `spc < 1`) are [`MinMax::EMPTY`], and
    /// so are the oldest columns if the writer lapped this reader during the
    /// query (a one-frame gap at the left edge instead of wrong data).
    ///
    /// **Hot path:** no allocation, no division per sample.
    pub fn columns(&self, ch: usize, first_col: u64, spc: f64, out: &mut [MinMax]) {
        let view = ChannelView::new(self, ch);
        let r = view.readable.clone();
        let mask = !(snap(spc, view.levels.len()) - 1);
        let mut a = column_start(first_col, spc) & mask;
        for (i, o) in out.iter_mut().enumerate() {
            let b = column_start(first_col + i as u64 + 1, spc) & mask;
            *o = view.range_min_max(a.max(r.start), b.min(r.end));
            a = b;
        }
        let intact = self.oldest_intact();
        if intact > r.start {
            for (i, o) in out.iter_mut().enumerate() {
                if column_start(first_col + i as u64, spc) & mask >= intact {
                    break;
                }
                *o = MinMax::EMPTY;
            }
        }
    }
}

/// One channel's data, resolved once per query call.
///
/// The ring position of sample `i` is `i % capacity`, but a `u64` division
/// costs ~20 cycles and a column touches ~50 positions. Instead we take
/// `base` = the largest multiple of the capacity ≤ `written`, once per call:
/// every readable index is then at `i − base`, or `i − base + capacity` if
/// it is below `base`. One compare and one subtraction. The same holds for
/// each pyramid level, whose base is `base / block size` (a shift, since
/// block sizes are powers of two).
struct ChannelView<'a> {
    ring: &'a [AtomicU32],
    levels: &'a [Level],
    ch: usize,
    cap: u64,
    base: u64,
    readable: Range<u64>,
}

impl<'a> ChannelView<'a> {
    // Lifetimes: `'a` ties the view's slices to the `Reader` they came from,
    // so the compiler rejects any use of a view after its reader is gone.
    fn new(reader: &'a Reader, ch: usize) -> Self {
        let sh = &*reader.shared;
        let written = reader.written();
        let cap = sh.capacity as u64;
        ChannelView {
            ring: sh.channel(ch),
            levels: &sh.levels,
            ch,
            cap,
            base: written / cap * cap,
            readable: written.saturating_sub(sh.history as u64)..written,
        }
    }

    /// Ring position of index `i` for a ring of `cap` entries starting at `base`.
    #[inline]
    fn pos(i: u64, base: u64, cap: u64) -> usize {
        let p = i.wrapping_sub(base);
        (if p >= cap { p.wrapping_add(cap) } else { p }) as usize
    }

    /// Min/max of `a..b`; the range must be readable (or empty).
    fn range_min_max(&self, a: u64, b: u64) -> MinMax {
        let mut acc = MinMax::EMPTY;
        if a >= b {
            return acc;
        }
        let block = BLOCK as u64;
        let (a0, b0) = (a.next_multiple_of(block), b / block * block);
        if self.levels.is_empty() || a0 >= b0 {
            return self.scan_raw(a, b, acc);
        }
        acc = self.scan_raw(a, a0, acc);
        acc = self.scan_raw(b0, b, acc);

        // Walk up the pyramid: at each level, take the blocks at the edges
        // that don't fill a whole parent, and hand the middle to the parent.
        let f = FANOUT as u64;
        let (mut lo, mut hi) = (a0 / block, b0 / block);
        for k in 0..self.levels.len() {
            let (lo1, hi1) = (lo.next_multiple_of(f), hi / f * f);
            if k + 1 == self.levels.len() || lo1 >= hi1 {
                return self.scan_level(k, lo, hi, acc);
            }
            acc = self.scan_level(k, lo, lo1, acc);
            acc = self.scan_level(k, hi1, hi, acc);
            lo = lo1 / f;
            hi = hi1 / f;
        }
        acc
    }

    fn scan_raw(&self, a: u64, b: u64, mut acc: MinMax) -> MinMax {
        if a >= b {
            return acc;
        }
        let start = Self::pos(a, self.base, self.cap);
        let len = (b - a) as usize;
        // At most two contiguous pieces: up to the end of the ring, then
        // from its start.
        let first = len.min(self.ring.len() - start);
        let pieces = [&self.ring[start..start + first], &self.ring[..len - first]];
        for piece in pieces {
            acc = acc.merge(min_max_of(piece));
        }
        acc
    }

    fn scan_level(&self, k: usize, lo: u64, hi: u64, mut acc: MinMax) -> MinMax {
        if lo >= hi {
            return acc;
        }
        let level = &self.levels[k];
        let shift = BLOCK.trailing_zeros() + k as u32 * FANOUT.trailing_zeros();
        let cap = level.cap as usize;
        let mm = &level.mm[self.ch * cap * 2..(self.ch + 1) * cap * 2];
        let start = Self::pos(lo, self.base >> shift, level.cap);
        let len = (hi - lo) as usize;
        let first = len.min(cap - start);
        let pieces = [
            &mm[start * 2..(start + first) * 2],
            &mm[..(len - first) * 2],
        ];
        for piece in pieces {
            for pair in piece.as_chunks::<2>().0 {
                acc = acc.merge(MinMax {
                    min: f32::from_bits(pair[0].load(Ordering::Relaxed)),
                    max: f32::from_bits(pair[1].load(Ordering::Relaxed)),
                });
            }
        }
        acc
    }
}

/// Min/max of a contiguous piece of the ring.
///
/// A plain fold. Four independent accumulators were measured 10–15 % *slower*
/// (ingest-bench, 1 s and 0.1 s windows): pieces are short (a column's worth),
/// and the CPU already overlaps neighbouring columns out of order.
#[inline]
fn min_max_of(piece: &[AtomicU32]) -> MinMax {
    piece.iter().fold(MinMax::EMPTY, |m, x| {
        m.include(f32::from_bits(x.load(Ordering::Relaxed)))
    })
}

/// Boundary granularity for `spc` samples per column: the largest pyramid
/// block `g` (16·4^k, k < levels) with `4·g ≤ spc`, or 1 (no rounding).
#[inline]
fn snap(spc: f64, levels: usize) -> u64 {
    let mut g = 1u64;
    let mut block = BLOCK as u64;
    for _ in 0..levels {
        if (block * 4) as f64 > spc {
            break;
        }
        g = block;
        block *= FANOUT as u64;
    }
    g
}

/// `⌊c·spc⌋`, before rounding to the pyramid grid.
#[inline]
fn column_start(c: u64, spc: f64) -> u64 {
    // f64 holds integers exactly up to 2^53: ~13 000 years at 22 kHz.
    (c as f64 * spc).floor() as u64
}

#[cfg(test)]
mod tests {
    use crate::MinMax;
    use crate::store::Writer;
    use lslviz_testutil::assert_no_alloc;

    struct Lcg(u64);
    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 11
        }
    }

    /// A store with `n` samples of a random walk on 3 channels, plus the
    /// same samples kept in a plain Vec for brute-force comparison.
    fn filled(history: usize, n: usize) -> (Writer, Vec<[f32; 3]>) {
        let mut w = Writer::new(3, history);
        let mut rng = Lcg(11);
        let mut all = Vec::with_capacity(n);
        let mut x = [0.0f32; 3];
        let mut chunk = Vec::new();
        while all.len() < n {
            chunk.clear();
            let m = (1 + rng.next_u64() % 500) as usize;
            for _ in 0..m.min(n - all.len()) {
                for v in &mut x {
                    *v += (rng.next_u64() % 2001) as f32 / 1000.0 - 1.0;
                }
                chunk.extend_from_slice(&x);
                all.push(x);
            }
            w.push_interleaved(&chunk);
        }
        (w, all)
    }

    fn brute(all: &[[f32; 3]], ch: usize, a: u64, b: u64) -> MinMax {
        all[a as usize..b as usize]
            .iter()
            .fold(MinMax::EMPTY, |m, s| m.include(s[ch]))
    }

    #[test]
    fn min_max_matches_brute_force_on_random_ranges() {
        let (w, all) = filled(40_000, 150_000);
        let r = w.reader();
        let readable = r.readable();
        let mut rng = Lcg(5);
        for _ in 0..3_000 {
            let span = readable.end - readable.start;
            let a = readable.start + rng.next_u64() % span;
            // Mix tiny, medium and full-length ranges.
            let max_len = [20, 2_000, span][(rng.next_u64() % 3) as usize];
            let b = (a + 1 + rng.next_u64() % max_len).min(readable.end);
            let ch = (rng.next_u64() % 3) as usize;
            assert_eq!(
                r.min_max(ch, a..b),
                brute(&all, ch, a, b),
                "{a}..{b} ch {ch}"
            );
        }
        // Clipping: ranges reaching outside the readable part.
        let (s, e) = (readable.start, readable.end);
        assert_eq!(r.min_max(0, 0..e + 1000), brute(&all, 0, s, e));
        assert!(r.min_max(0, e..e + 10).is_empty());
    }

    #[test]
    fn columns_match_brute_force_and_are_aligned() {
        let (w, all) = filled(40_000, 100_000);
        let r = w.reader();
        let readable = r.readable();
        for spc in [0.5, 1.0, 7.3, 16.0, 213.33, 4_096.0] {
            let first = (readable.start as f64 / spc) as u64 + 1;
            let mut out = vec![MinMax::EMPTY; 300];
            r.columns(1, first, spc, &mut out);
            for (i, got) in out.iter().enumerate() {
                let c = first + i as u64;
                let a = r.column_start(c, spc).max(readable.start);
                let b = r.column_start(c + 1, spc).min(readable.end);
                // Rounding moves a boundary by less than a quarter column.
                assert!(((c as f64 * spc) - r.column_start(c, spc) as f64) < (spc / 4.0).max(1.0));
                let want = if a < b {
                    brute(&all, 1, a, b)
                } else {
                    MinMax::EMPTY
                };
                assert_eq!(*got, want, "spc {spc} column {c}");
            }
            // Asking for a later window gives identical values for the
            // overlapping columns (stable while scrolling).
            let mut shifted = vec![MinMax::EMPTY; 300];
            r.columns(1, first + 10, spc, &mut shifted);
            assert_eq!(&out[10..], &shifted[..290]);
        }
    }

    #[test]
    fn columns_cover_every_sample_exactly_once() {
        let (w, _) = filled(40_000, 50_000);
        let r = w.reader();
        for spc in [3.7, 64.0, 100.0, 1_000.0, 20_000.0] {
            let mut prev = r.column_start(100, spc);
            for c in 101..400 {
                let s = r.column_start(c, spc);
                assert!(s >= prev, "boundaries must not go backwards");
                prev = s;
            }
        }
        assert_eq!(super::snap(63.9, 6), 1);
        assert_eq!(super::snap(64.0, 6), 16);
        assert_eq!(super::snap(229.0, 6), 16);
        assert_eq!(super::snap(256.0, 6), 64);
        assert_eq!(super::snap(1e9, 2), 64); // limited by the number of levels
    }

    #[test]
    fn columns_do_not_allocate() {
        let (w, _) = filled(40_000, 60_000);
        let r = w.reader();
        let mut out = vec![MinMax::EMPTY; 1_920];
        let spc = 40_000.0 / 1_920.0;
        let first = (r.readable().start as f64 / spc) as u64 + 1;
        assert_no_alloc(|| {
            for ch in 0..3 {
                r.columns(ch, first, spc, &mut out);
            }
        });
    }
}

//! The history of one stream: channel-major rings plus a min/max pyramid.
//!
//! ```text
//! raw ring, per channel:   s0 s1 s2 … s15 | s16 … s31 | …        capacity samples
//! level 0  (16 samples):   [min,max]      | [min,max] | …       capacity / 16
//! level 1  (64 samples):   [min,max]                  | …       capacity / 64
//! level k  (16·4^k):       …
//! ```
//!
//! **One writer, many readers, no locks.** The [`Writer`] is the only code
//! that stores samples; it is not `Clone`, so the compiler guarantees there is
//! only one. [`Reader`]s (cheap to clone) read concurrently. They coordinate
//! through a single atomic counter, `written`:
//!
//! 1. the writer stores samples and pyramid entries (`Relaxed`),
//! 2. then publishes the new count with `Release`;
//! 3. a reader loads the count with `Acquire` and may then read everything
//!    below it.
//!
//! Release/Acquire is the pairing that makes step 1 visible to step 3: a
//! reader that sees the new count is guaranteed to also see the data written
//! before it. (Python analogy: none, since the GIL hides this; in C++ it is
//! the same memory model.)
//!
//! **Why atomics for the samples, too?** Another thread may read a slot
//! while the writer overwrites it (the oldest data, at the far end of the
//! ring). With plain `f32`s that is a data race, which Rust forbids in safe
//! code. `AtomicU32` holding the `f32` bits makes it legal; `Relaxed` atomic
//! loads/stores compile to ordinary moves on x86 and ARM.
//!
//! **Detecting a lapped reader (seqlock pattern).** Readers stay in the
//! newest `history` samples, and the ring has some slack beyond that, so the
//! writer normally never touches what a reader looks at. But a reader thread
//! that is descheduled mid-query (a busy machine) could be lapped. So the
//! writer *announces* how far it is about to write (`writing_to`, followed by
//! a `Release` fence) before storing anything; after reading, a reader issues
//! an `Acquire` fence and checks `writing_to`. If the writer has started to
//! overwrite part of what was read, that part is discarded
//! ([`Reader::oldest_intact`]). Cost: one atomic store per chunk, one load per
//! query.
//!
//! **Rewriting history (M9).** After a filter change the ingest thread
//! re-filters the history and overwrites it in place
//! ([`Writer::rewrite_interleaved`]), oldest first. It publishes how far it
//! got ([`Reader::rewrites`]), so caches of query results recompute only the
//! columns that changed. A reader that reads a range while it is being
//! rewritten may get a mix of old and new values for that moment; the next
//! query sees the new ones.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::MinMax;

/// Samples per level-0 pyramid block (`B` in the design notes).
pub const BLOCK: usize = 16;
/// Level-k blocks per level-(k+1) block (`F` in the design notes).
pub const FANOUT: usize = 4;

/// One pyramid level: `(min, max)` pairs, stored next to each other so that a
/// query loads both with one cache line.
pub(crate) struct Level {
    /// Blocks kept per channel (= ring capacity / `block`).
    pub(crate) cap: u64,
    /// `channels × cap × 2` values: `[ch][block][min, max]`.
    pub(crate) mm: Box<[AtomicU32]>,
}

impl Level {
    #[inline]
    fn slot(&self, ch: usize, block: u64) -> usize {
        (ch * self.cap as usize + (block % self.cap) as usize) * 2
    }

    #[inline]
    pub(crate) fn get(&self, ch: usize, block: u64) -> MinMax {
        let i = self.slot(ch, block);
        MinMax {
            min: f32::from_bits(self.mm[i].load(Ordering::Relaxed)),
            max: f32::from_bits(self.mm[i + 1].load(Ordering::Relaxed)),
        }
    }

    #[inline]
    fn set(&self, ch: usize, block: u64, v: MinMax) {
        let i = self.slot(ch, block);
        self.mm[i].store(v.min.to_bits(), Ordering::Relaxed);
        self.mm[i + 1].store(v.max.to_bits(), Ordering::Relaxed);
    }
}

/// Everything shared between the writer and the readers. Only atomics and
/// immutable sizes, so it is automatically `Sync` (shareable across threads).
pub(crate) struct Shared {
    /// Unique per store (see [`Reader::id`]).
    id: u64,
    pub(crate) channels: usize,
    /// Samples kept per channel; a multiple of the top level's block size.
    pub(crate) capacity: usize,
    /// Samples a reader may rely on (≤ capacity − slack).
    pub(crate) history: usize,
    /// `channels × capacity` sample bits, channel-major.
    pub(crate) data: Box<[AtomicU32]>,
    /// Pyramid, finest level first. May be empty for very short histories.
    pub(crate) levels: Box<[Level]>,
    /// Samples written so far (per channel). Published with `Release`.
    written: AtomicU64,
    /// End of the range the writer is about to store (≥ `written`).
    /// Announced *before* storing; see "Detecting a lapped reader" above.
    writing_to: AtomicU64,
    /// Rewrites (see "Rewriting history"): a counter of started rewrites,
    /// where the current one started and how far it got (`Release`).
    rewrite_gen: AtomicU64,
    rewrite_from: AtomicU64,
    rewrite_to: AtomicU64,
}

/// Progress of the latest history rewrite, from [`Reader::rewrites`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewrites {
    /// Number of rewrites started so far (0: never rewritten).
    pub generation: u64,
    /// Samples rewritten by the latest one so far.
    pub done: Range<u64>,
}

impl Shared {
    #[inline]
    pub(crate) fn channel(&self, ch: usize) -> &[AtomicU32] {
        &self.data[ch * self.capacity..(ch + 1) * self.capacity]
    }
}

/// Source of [`Reader::id`]s: a process-wide counter.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn atomic_zeros(n: usize) -> Box<[AtomicU32]> {
    (0..n).map(|_| AtomicU32::new(0)).collect()
}

/// The only writer of a stream's history. Lives on the ingest thread.
pub struct Writer {
    shared: Arc<Shared>,
    /// Private copy of `written`, so the hot path never reads the atomic.
    written: u64,
    /// `written % capacity`, kept incrementally (no division per chunk).
    pos: usize,
    /// Per channel: min/max of the level-0 block that is still filling up.
    partial: Box<[MinMax]>,
}

impl Writer {
    /// Allocates the history of a stream: `channels` channels, of which the
    /// last `history` samples are always readable.
    ///
    /// The ring is a little larger than `history` (≈ 3 % "slack", rounded up
    /// to whole pyramid blocks). Readers only read the newest `history`
    /// samples, so the writer can run ahead by the slack before it overwrites
    /// anything a slow reader may still be looking at. At 22 kHz the slack is
    /// more than half a second, far longer than any query takes.
    ///
    /// All memory is allocated here, once; pushing never allocates.
    ///
    /// # Panics
    /// If `channels` or `history` is zero, or the sizes overflow `usize`.
    pub fn new(channels: usize, history: usize) -> Writer {
        assert!(
            channels > 0 && history > 0,
            "a store needs channels and history"
        );
        let slack = (history / 32).max(1024);
        let needed = history.checked_add(slack).expect("history too large");

        // Top level: the largest block size that still fits ≥ 8 times into
        // the ring, so the coarsest level isn't just one or two blocks.
        let mut n_levels = 0;
        let mut block = BLOCK;
        while block * 8 <= needed {
            n_levels += 1;
            block *= FANOUT;
        }
        let top_block = if n_levels == 0 {
            BLOCK
        } else {
            BLOCK * FANOUT.pow(n_levels as u32 - 1)
        };
        let capacity = needed.next_multiple_of(top_block);

        let levels = (0..n_levels)
            .map(|k| {
                let block = (BLOCK * FANOUT.pow(k as u32)) as u64;
                let cap = capacity as u64 / block;
                Level {
                    cap,
                    mm: atomic_zeros(channels * cap as usize * 2),
                }
            })
            .collect();
        let total = channels.checked_mul(capacity).expect("store too large");
        let shared = Arc::new(Shared {
            // Relaxed: the counter only has to hand out distinct numbers.
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            channels,
            capacity,
            history,
            data: atomic_zeros(total),
            levels,
            written: AtomicU64::new(0),
            writing_to: AtomicU64::new(0),
            rewrite_gen: AtomicU64::new(0),
            rewrite_from: AtomicU64::new(0),
            rewrite_to: AtomicU64::new(0),
        });
        Writer {
            shared,
            written: 0,
            pos: 0,
            partial: vec![MinMax::EMPTY; channels].into_boxed_slice(),
        }
    }

    /// A new reader of this store. Readers can be cloned and sent to other
    /// threads; they hold the memory alive via reference counting (`Arc`).
    pub fn reader(&self) -> Reader {
        Reader {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Number of channels.
    pub fn channels(&self) -> usize {
        self.shared.channels
    }

    /// Samples per channel written so far.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Appends interleaved samples (`s0c0 s0c1 … s0cN s1c0 …`, as LSL delivers
    /// them): de-interleaves them into the channel rings and updates the
    /// pyramid in the same pass, so each value is read exactly once.
    ///
    /// **Hot path:** no allocation, no lock, no system call.
    ///
    /// # Panics
    /// In debug builds, if `data.len()` is not a multiple of the channel count
    /// (release builds ignore the incomplete last sample).
    pub fn push_interleaved(&mut self, data: &[f32]) {
        let sh = &*self.shared;
        let c = sh.channels;
        debug_assert_eq!(data.len() % c, 0, "incomplete sample in chunk");
        let n = data.len() / c;
        if n == 0 {
            return;
        }
        let cap = sh.capacity;

        // Announce the overwrite before doing it. The Release fence keeps the
        // announcement from being reordered after the sample stores below.
        sh.writing_to
            .store(self.written + n as u64, Ordering::Relaxed);
        fence(Ordering::Release);

        for ch in 0..c {
            let ring = sh.channel(ch);
            let mut acc = self.partial[ch];
            let mut pos = self.pos;
            let mut idx = self.written;
            let mut s = 0;
            while s < n {
                // Process up to the end of the current level-0 block. The
                // capacity is a multiple of BLOCK, so a block never wraps.
                let in_block = idx as usize % BLOCK; // BLOCK is a power of 2: compiles to a mask
                let len = (n - s).min(BLOCK - in_block);
                // `step_by(c)` walks one channel through the interleaved data.
                let src = data[s * c + ch..].iter().step_by(c);
                for (slot, &x) in ring[pos..pos + len].iter().zip(src) {
                    slot.store(x.to_bits(), Ordering::Relaxed);
                    acc = acc.include(x);
                }
                s += len;
                idx += len as u64;
                pos += len;
                if pos == cap {
                    pos = 0;
                }
                if in_block + len == BLOCK {
                    complete_block(sh, ch, idx / BLOCK as u64 - 1, acc);
                    acc = MinMax::EMPTY;
                }
            }
            self.partial[ch] = acc;
        }

        self.written += n as u64;
        self.pos = (self.pos + n) % cap;
        // Publish: everything stored above becomes visible to readers that
        // load `written` with Acquire.
        sh.written.store(self.written, Ordering::Release);
    }
}

impl Writer {
    /// Starts a rewrite of the history from sample `from` on (see
    /// "Rewriting history" above). Readers learn about it through
    /// [`Reader::rewrites`].
    pub fn begin_rewrite(&mut self, from: u64) {
        let sh = &*self.shared;
        sh.rewrite_from.store(from, Ordering::Relaxed);
        sh.rewrite_to.store(from, Ordering::Relaxed);
        // Release: a reader that sees the new generation also sees `from`.
        sh.rewrite_gen.fetch_add(1, Ordering::Release);
    }

    /// Overwrites samples `start..` (already written) with the interleaved
    /// `data` and recomputes the pyramid blocks they touch. Samples older
    /// than the readable history are skipped. Then publishes the rewrite's
    /// progress up to the end of `data`.
    ///
    /// **Hot path** (runs in slices between chunks): no allocation.
    ///
    /// # Panics
    /// If the range reaches beyond the samples written so far.
    pub fn rewrite_interleaved(&mut self, start: u64, data: &[f32]) {
        let c = self.shared.channels;
        debug_assert_eq!(data.len() % c, 0, "incomplete sample in chunk");
        let n = (data.len() / c) as u64;
        let end = start + n;
        assert!(end <= self.written, "rewrite beyond the written samples");
        let oldest = self.written.saturating_sub(self.shared.history as u64);
        let skip = oldest.saturating_sub(start).min(n);
        let from = start + skip;
        if from < end {
            self.store_samples(from, &data[skip as usize * c..]);
            self.recompute_pyramid(from..end);
        }
        // Release: a reader that sees the progress also sees the new data.
        self.shared.rewrite_to.store(end, Ordering::Release);
    }

    /// Stores interleaved `data` at samples `from..` of the rings (no
    /// pyramid update).
    fn store_samples(&self, from: u64, data: &[f32]) {
        let sh = &*self.shared;
        let c = sh.channels;
        let cap = sh.capacity as u64;
        for ch in 0..c {
            let ring = sh.channel(ch);
            let src = data[ch..].iter().step_by(c);
            let mut pos = (from % cap) as usize;
            for &x in src {
                ring[pos].store(x.to_bits(), Ordering::Relaxed);
                pos += 1;
                if pos == sh.capacity {
                    pos = 0;
                }
            }
        }
    }

    /// Recomputes the pyramid entries over `range` (and the min/max of the
    /// block still filling up, if `range` reaches into it) from the ring.
    fn recompute_pyramid(&mut self, range: Range<u64>) {
        let sh = &*self.shared;
        let cap = sh.capacity as u64;
        // Blocks that start before this are partly overwritten by newer
        // samples (their slots belong to newer blocks): never touched.
        let in_ring = self.written.saturating_sub(cap);
        let block = BLOCK as u64;
        let minmax = |ch: usize, from: u64, to: u64| {
            let ring = sh.channel(ch);
            let p = (from % cap) as usize; // blocks never wrap (cap % BLOCK == 0)
            ring[p..p + (to - from) as usize]
                .iter()
                .fold(MinMax::EMPTY, |acc, x| {
                    acc.include(f32::from_bits(x.load(Ordering::Relaxed)))
                })
        };
        let blocks = range.start / block..(range.end - 1) / block + 1;
        for ch in 0..sh.channels {
            for b in blocks.clone() {
                let (from, to) = (b * block, (b + 1) * block);
                if from < in_ring {
                    continue;
                }
                if to <= self.written {
                    if let Some(level) = sh.levels.first() {
                        level.set(ch, b, minmax(ch, from, to));
                    }
                } else {
                    // The block still filling up: its min/max so far.
                    self.partial[ch] = minmax(ch, from, self.written);
                }
            }
        }
        // Coarser levels, from their (already updated) children. Only
        // complete blocks: an incomplete one is set when it completes.
        let mut size = block;
        for k in 1..sh.levels.len() {
            let (child, level) = (&sh.levels[k - 1], &sh.levels[k]);
            size *= FANOUT as u64;
            for p in range.start / size..(range.end - 1) / size + 1 {
                if p * size < in_ring || (p + 1) * size > self.written {
                    continue;
                }
                for ch in 0..sh.channels {
                    let first = p * FANOUT as u64;
                    let mm = (first..first + FANOUT as u64)
                        .fold(MinMax::EMPTY, |acc, i| acc.merge(child.get(ch, i)));
                    level.set(ch, p, mm);
                }
            }
        }
    }
}

/// Stores a finished level-0 block and cascades up: whenever a block is the
/// last of its group of `FANOUT`, its parent is complete too.
#[inline]
fn complete_block(sh: &Shared, ch: usize, block: u64, mm: MinMax) {
    let Some((first, rest)) = sh.levels.split_first() else {
        return; // history too short for a pyramid
    };
    first.set(ch, block, mm);
    let mut child = block;
    let mut child_level = first;
    for level in rest {
        if child % FANOUT as u64 != FANOUT as u64 - 1 {
            break;
        }
        let parent = child / FANOUT as u64;
        let first_child = parent * FANOUT as u64;
        let mut acc = MinMax::EMPTY;
        for i in 0..FANOUT as u64 {
            acc = acc.merge(child_level.get(ch, first_child + i));
        }
        level.set(ch, parent, acc);
        child = parent;
        child_level = level;
    }
}

/// Read access to a stream's history, from any thread. Cheap to clone.
#[derive(Clone)]
pub struct Reader {
    pub(crate) shared: Arc<Shared>,
}

impl Reader {
    /// A number that identifies this store for the life of the process:
    /// readers of the same store have the same id, different stores never
    /// do (not even one allocated where a freed one was). Caches use it to
    /// notice that they are fed from a different store.
    pub fn id(&self) -> u64 {
        self.shared.id
    }

    /// Number of channels.
    pub fn channels(&self) -> usize {
        self.shared.channels
    }

    /// Samples per channel that are guaranteed readable (the `history`
    /// passed to [`Writer::new`]).
    pub fn history(&self) -> usize {
        self.shared.history
    }

    /// Samples per channel actually allocated (history + slack, rounded).
    pub fn capacity(&self) -> usize {
        self.shared.capacity
    }

    /// Number of pyramid levels.
    pub fn levels(&self) -> usize {
        self.shared.levels.len()
    }

    /// Samples per channel written so far (`Acquire`: everything below this
    /// index is visible to this thread).
    pub fn written(&self) -> u64 {
        self.shared.written.load(Ordering::Acquire)
    }

    /// The absolute sample indices that can be read right now.
    pub fn readable(&self) -> Range<u64> {
        let w = self.written();
        w.saturating_sub(self.shared.history as u64)..w
    }

    /// Progress of the latest history rewrite (see "Rewriting history").
    pub fn rewrites(&self) -> Rewrites {
        let sh = &*self.shared;
        loop {
            let generation = sh.rewrite_gen.load(Ordering::Acquire);
            let from = sh.rewrite_from.load(Ordering::Relaxed);
            let to = sh.rewrite_to.load(Ordering::Acquire);
            // A rewrite started while we read: read again (rare).
            if sh.rewrite_gen.load(Ordering::Acquire) == generation {
                return Rewrites {
                    generation,
                    done: from..to.max(from),
                };
            }
        }
    }

    /// Oldest sample index that the writer has not started to overwrite.
    ///
    /// Call this *after* reading samples: if the oldest index read is below
    /// the result, the writer lapped this reader during the read and that
    /// part of the result must be discarded. (The Acquire fence pairs with the
    /// writer's Release fence: if any value we read came from the overwrite,
    /// we are guaranteed to see its announcement here.)
    pub fn oldest_intact(&self) -> u64 {
        fence(Ordering::Acquire);
        let w = self.shared.writing_to.load(Ordering::Relaxed);
        w.saturating_sub(self.shared.capacity as u64)
    }

    /// Bytes of sample and pyramid memory held by this store.
    pub fn memory_bytes(&self) -> usize {
        let pyramid: usize = self.shared.levels.iter().map(|l| l.mm.len()).sum();
        (self.shared.data.len() + pyramid) * size_of::<AtomicU32>()
    }

    /// Copies samples `start..start + out.len()` of channel `ch` into `out`.
    /// Returns `false` if that range isn't readable (or was overwritten while
    /// copying; `out` then holds partly newer data and must be ignored).
    pub fn read(&self, ch: usize, start: u64, out: &mut [f32]) -> bool {
        let r = self.readable();
        if start < r.start || start + out.len() as u64 > r.end {
            return false;
        }
        let ring = self.shared.channel(ch);
        let cap = self.shared.capacity as u64;
        for (i, o) in out.iter_mut().enumerate() {
            let pos = ((start + i as u64) % cap) as usize;
            *o = f32::from_bits(ring[pos].load(Ordering::Relaxed));
        }
        start >= self.oldest_intact()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;

    /// Deterministic pseudo-random numbers (no `rand` crate needed).
    pub(crate) struct Lcg(pub u64);
    impl Lcg {
        pub fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 11
        }
        pub fn next_f32(&mut self) -> f32 {
            (self.next_u64() % 20_001) as f32 / 100.0 - 100.0
        }
    }

    #[test]
    fn sizes_are_rounded_to_whole_top_blocks() {
        let w = Writer::new(3, 440_000); // 20 s at 22 kHz
        let r = w.reader();
        assert!(r.capacity() >= 440_000 + 440_000 / 32);
        let top = BLOCK * FANOUT.pow(r.levels() as u32 - 1);
        assert_eq!(r.capacity() % top, 0);
        assert!(r.capacity() / top >= 8);
        // ≈ 17 % pyramid overhead on top of the samples.
        let samples = 3 * r.capacity() * 4;
        let overhead = r.memory_bytes() as f64 / samples as f64 - 1.0;
        assert!((0.15..0.18).contains(&overhead), "{overhead}");

        // 10 + 1024 slack: levels of 16 and 64 samples (each fits ≥ 8 times).
        let tiny = Writer::new(1, 10).reader();
        assert_eq!(tiny.levels(), 2);
    }

    #[test]
    fn deinterleaves_into_channels_and_wraps() {
        let mut w = Writer::new(2, 100);
        let r = w.reader();
        let cap = r.capacity() as u64;
        let total = cap * 2 + 37;
        let mut chunk = Vec::new();
        let mut i = 0u64;
        while i < total {
            chunk.clear();
            for s in i..(i + 53).min(total) {
                chunk.push(s as f32);
                chunk.push(-(s as f32));
            }
            w.push_interleaved(&chunk);
            i += 53;
        }
        assert_eq!(r.written(), total);
        let mut out = [0.0f32; 5];
        assert!(r.read(0, total - 5, &mut out));
        assert_eq!(out, [0, 1, 2, 3, 4].map(|k| (total - 5 + k) as f32));
        assert!(r.read(1, total - 100, &mut out));
        assert_eq!(out[0], -((total - 100) as f32));
        assert!(!r.read(0, total - 101, &mut out), "older than history");
        assert!(!r.read(0, total - 4, &mut out), "not written yet");
    }

    #[test]
    fn push_does_not_allocate() {
        let mut w = Writer::new(100, 22_000);
        let chunk = vec![1.0f32; 100 * 220];
        w.push_interleaved(&chunk); // warm-up (nothing to allocate anyway)
        assert_no_alloc(|| {
            for _ in 0..300 {
                w.push_interleaved(&chunk); // wraps the ring several times
            }
        });
    }

    #[test]
    fn pyramid_matches_brute_force_after_wrapping() {
        let mut w = Writer::new(2, 5_000);
        let r = w.reader();
        let mut rng = Lcg(7);
        let mut all: Vec<[f32; 2]> = Vec::new();
        let mut chunk = Vec::new();
        while all.len() < 30_000 {
            let n = 1 + (rng.next_u64() % 300) as usize; // irregular chunk sizes
            chunk.clear();
            for _ in 0..n {
                let s = [rng.next_f32(), rng.next_f32()];
                chunk.extend_from_slice(&s);
                all.push(s);
            }
            w.push_interleaved(&chunk);
        }
        let written = all.len() as u64;
        for (k, level) in r.shared.levels.iter().enumerate() {
            let block = (BLOCK * FANOUT.pow(k as u32)) as u64;
            // Every complete block still inside the ring.
            let newest = written / block;
            let oldest = (written - r.capacity() as u64).div_ceil(block);
            for b in oldest..newest {
                for ch in 0..2 {
                    let lo = (b * block) as usize;
                    let want = all[lo..lo + block as usize]
                        .iter()
                        .fold(MinMax::EMPTY, |a, s| a.include(s[ch]));
                    assert_eq!(level.get(ch, b), want, "level {k} block {b} ch {ch}");
                }
            }
        }
    }

    /// Checks every complete pyramid block still in the ring against
    /// `all` (all samples ever written).
    fn assert_pyramid(r: &Reader, all: &[[f32; 2]]) {
        let written = all.len() as u64;
        for (k, level) in r.shared.levels.iter().enumerate() {
            let block = (BLOCK * FANOUT.pow(k as u32)) as u64;
            let newest = written / block;
            let oldest = written.saturating_sub(r.capacity() as u64).div_ceil(block);
            for b in oldest..newest {
                for ch in 0..2 {
                    let lo = (b * block) as usize;
                    let want = all[lo..lo + block as usize]
                        .iter()
                        .fold(MinMax::EMPTY, |a, s| a.include(s[ch]));
                    assert_eq!(level.get(ch, b), want, "level {k} block {b} ch {ch}");
                }
            }
        }
    }

    #[test]
    fn rewrites_update_samples_pyramid_and_progress() {
        let mut w = Writer::new(2, 5_000);
        let r = w.reader();
        let mut rng = Lcg(11);
        let mut all: Vec<[f32; 2]> = Vec::new();
        let mut push = |w: &mut Writer, all: &mut Vec<[f32; 2]>, n: usize| {
            let mut chunk = Vec::new();
            for _ in 0..n {
                let s = [rng.next_f32(), rng.next_f32()];
                chunk.extend_from_slice(&s);
                all.push(s);
            }
            w.push_interleaved(&chunk);
        };
        push(&mut w, &mut all, 12_345); // ends inside a block
        assert_eq!(r.rewrites().generation, 0);

        // Rewrite from before the readable history (skipped) to the end,
        // in irregular slices, with values far outside the old range.
        let start = r.readable().start - 100;
        w.begin_rewrite(start);
        assert_eq!(r.rewrites().done, start..start);
        let mut at = start;
        for n in [1u64, 15, 333, 4_000, 10_000] {
            let n = n.min(all.len() as u64 - at);
            let new: Vec<f32> = (at..at + n)
                .flat_map(|i| [i as f32 + 1e6, -(i as f32) - 1e6])
                .collect();
            // Rewriting allocates nothing.
            assert_no_alloc(|| w.rewrite_interleaved(at, &new));
            for i in at..at + n {
                if i >= r.readable().start {
                    all[i as usize] = [i as f32 + 1e6, -(i as f32) - 1e6];
                }
            }
            at += n;
            assert_eq!(r.rewrites().done, start..at);
        }
        assert_eq!(r.rewrites().generation, 1);
        let mut out = [0.0f32; 2];
        assert!(r.read(1, 10_000, &mut out));
        assert_eq!(out, [-10_000.0 - 1e6, -10_001.0 - 1e6]);
        assert_pyramid(&r, &all);
        // The block that was still filling up completes correctly.
        push(&mut w, &mut all, 500);
        assert_pyramid(&r, &all);
    }

    #[test]
    fn concurrent_reader_sees_consistent_data() {
        // The writer pushes value = sample index (+ 0.25 per channel), exact
        // in f32 below 2^22, far faster than real time, so it laps the
        // reader often. A reader on another thread checks every result: the
        // max must be exact, and the min may only be *later* than requested
        // (the lapped oldest part is dropped), never stale or torn data.
        let mut w = Writer::new(4, 3_000);
        let r = w.reader();
        let total: u64 = 2_000_000;
        let reader_thread = std::thread::spawn(move || {
            let mut checks = 0u64;
            let mut rng = Lcg(3);
            loop {
                let range = r.readable();
                if range.end >= total {
                    break;
                }
                if range.end - range.start < 2 {
                    continue;
                }
                let span = range.end - range.start;
                let a = range.start + rng.next_u64() % span;
                let b = a + 1 + rng.next_u64() % (range.end - a);
                let ch = (rng.next_u64() % 4) as usize;
                let mm = r.min_max(ch, a..b);
                if mm.is_empty() {
                    continue; // lapped entirely
                }
                let off = ch as f32 * 0.25;
                assert_eq!(mm.max, (b - 1) as f32 + off, "range {a}..{b} ch {ch}");
                assert!(
                    mm.min >= a as f32 + off,
                    "stale data in {a}..{b} ch {ch}: {mm:?}"
                );
                assert_eq!(
                    mm.min.fract(),
                    off,
                    "torn value in {a}..{b} ch {ch}: {mm:?}"
                );
                checks += 1;
            }
            checks
        });
        let mut chunk = Vec::new();
        let mut i = 0u64;
        while i < total {
            chunk.clear();
            for s in i..(i + 97).min(total) {
                for ch in 0..4 {
                    chunk.push(s as f32 + ch as f32 * 0.25);
                }
            }
            w.push_interleaved(&chunk);
            i += 97;
        }
        let checks = reader_thread.join().expect("reader thread panicked");
        assert!(checks > 100, "reader ran only {checks} checks");
    }
}

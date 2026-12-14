//! The two planes of a stream's history: **raw** (as received, as `f32`)
//! and **filtered** (after CAR and filters).
//!
//! ```text
//!                          ┌─► raw plane       (Writer: rings + pyramid)   optional
//! interleaved chunk ──────┤
//!                          └─► CAR + filters ─► filtered plane (Writer)      always
//! ```
//!
//! Each plane is a complete [`store`](crate::store): its own channel rings,
//! its own min/max pyramid, one writer and any number of lock-free readers.
//! Both planes count samples from the same start, so **a sample index means
//! the same sample in both**. A tile switches between raw and filtered just
//! by reading the other plane; nothing is recomputed.
//!
//! Why keep raw data at all (it doubles the memory)? It lets a filter
//! change re-filter the whole history instead of only new data (M9), and
//! lets PSD/TFR choose raw or filtered over the whole history. The store
//! costs about 1.5 ns per value (measured with `tools/ingest-bench`), so the
//! second plane costs memory, not CPU. On machines short of memory the raw
//! plane can be switched off (`raw history = 0`); then every reader gets the
//! filtered plane.
//!
//! **Re-filtering (M9).** After a filter change, the filtered history is
//! computed again from the raw plane: [`Planes::start_refilter`], then
//! [`Planes::refilter_step`] between chunks until it reports that it has
//! caught up. The filter runs forward (causal, as live), from the oldest raw
//! sample to the newest, so the result is what live filtering would have
//! produced had the new filter always been on. Meanwhile new chunks keep
//! arriving and are filtered live by a second instance of the new filter,
//! so the view keeps scrolling; the re-filter overwrites that part too as it
//! passes, and once it reaches the newest sample its filter state *is* the
//! live state: no seam anywhere.

use crate::store::{Reader, Writer};

/// Values re-filtered per [`Planes::refilter_step`]: ~0.5 ms of work.
const SLICE_VALUES: usize = 1 << 16;

/// Which plane of a stream's history to read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Plane {
    /// After CAR and filters. Always present.
    #[default]
    Filtered,
    /// As received. Absent when the raw history is 0.
    Raw,
}

impl Plane {
    pub const ALL: [Plane; 2] = [Plane::Filtered, Plane::Raw];

    pub fn label(self) -> &'static str {
        match self {
            Plane::Filtered => "filtered",
            Plane::Raw => "raw",
        }
    }
}

/// The writing side of both planes. Lives on the ingest thread, which is
/// the only writer of both (also later, when re-filtering the history).
pub struct Planes {
    filtered: Writer,
    raw: Option<Writer>,
    /// To read the raw plane back while re-filtering.
    raw_reader: Option<Reader>,
    /// Next sample of a running re-filter.
    refilter: Option<u64>,
    /// Interleaved slice being re-filtered, and one channel of it.
    slice: Vec<f32>,
    one_channel: Vec<f32>,
}

impl Planes {
    /// Allocates the planes of a stream with `channels` channels:
    /// `history` samples of filtered data and `raw_history` samples of raw
    /// data (0: no raw plane).
    ///
    /// All memory is allocated here, once; [`Planes::push`] never allocates.
    ///
    /// # Panics
    /// If `channels` or `history` is zero, or the sizes overflow `usize`
    /// (as [`Writer::new`]).
    pub fn new(channels: usize, history: usize, raw_history: usize) -> Planes {
        // `bool::then` runs the closure only if the condition holds:
        // `Some(Writer::new(..))` or `None`, without an if/else.
        let raw = (raw_history > 0).then(|| Writer::new(channels, raw_history));
        let frames = (SLICE_VALUES / channels).max(16);
        let has_raw = raw.is_some();
        Planes {
            filtered: Writer::new(channels, history),
            raw_reader: raw.as_ref().map(Writer::reader),
            raw,
            refilter: None,
            slice: if has_raw {
                vec![0.0; frames * channels]
            } else {
                Vec::new()
            },
            one_channel: if has_raw {
                vec![0.0; frames]
            } else {
                Vec::new()
            },
        }
    }

    /// Readers of both planes, for other threads.
    pub fn reader(&self) -> PlanesReader {
        PlanesReader {
            filtered: self.filtered.reader(),
            raw: self.raw.as_ref().map(Writer::reader),
        }
    }

    /// Appends one chunk to both planes. `raw` and `filtered` are interleaved
    /// (`s0c0 s0c1 … s1c0 …`) and hold the same samples, before and after
    /// the filters. Until the filters arrive (M9) the ingest thread passes
    /// the same slice twice. Without a raw plane, `raw` is ignored.
    ///
    /// The raw plane is written first, so when a reader sees a sample in
    /// the filtered plane, its raw version is there too.
    ///
    /// **Hot path:** no allocation, no lock, no system call.
    pub fn push(&mut self, raw: &[f32], filtered: &[f32]) {
        debug_assert_eq!(raw.len(), filtered.len(), "planes got different chunks");
        if let Some(w) = &mut self.raw {
            w.push_interleaved(raw);
        }
        self.filtered.push_interleaved(filtered);
    }

    /// Samples per channel written so far (the same in both planes).
    pub fn written(&self) -> u64 {
        self.filtered.written()
    }

    /// Whether this stream keeps raw data (and so can re-filter).
    pub fn has_raw(&self) -> bool {
        self.raw.is_some()
    }

    /// Starts re-filtering the history from the oldest raw sample (see the
    /// module documentation); a running one starts over. Returns `false`
    /// without a raw plane: then a filter change applies to new data only.
    pub fn start_refilter(&mut self) -> bool {
        let Some(raw) = &self.raw_reader else {
            return false;
        };
        let from = raw.readable().start;
        self.filtered.begin_rewrite(from);
        self.refilter = Some(from);
        true
    }

    /// Whether a re-filter is running.
    pub fn refiltering(&self) -> bool {
        self.refilter.is_some()
    }

    /// Re-filters the next slice of the history (≤ 64 Ki values) with
    /// `filter`, which gets interleaved raw samples to filter in place, in
    /// order, oldest first. Returns `true` once the re-filter has reached the
    /// newest sample (or none is running): from then on, `filter`'s state
    /// continues the live stream.
    ///
    /// `impl FnMut(&mut [f32])` means "any function or closure that may
    /// change its own state" (Python: any callable), here a filter chain.
    ///
    /// **Hot path:** no allocation.
    pub fn refilter_step(&mut self, mut filter: impl FnMut(&mut [f32])) -> bool {
        let (Some(mut at), Some(raw)) = (self.refilter, &self.raw_reader) else {
            self.refilter = None;
            return true;
        };
        // Samples that have left the raw ring in the meantime are skipped
        // (only possible right at the start, after the first live chunk).
        at = at.max(raw.readable().start);
        let written = self.filtered.written();
        let c = self.filtered.channels();
        let frames = ((written - at) as usize).min(self.one_channel.len());
        if frames > 0 {
            let slice = &mut self.slice[..frames * c];
            for ch in 0..c {
                let one = &mut self.one_channel[..frames];
                // Only this thread writes, so the read can't be lapped.
                let ok = raw.read(ch, at, one);
                debug_assert!(ok, "raw samples {at}.. not readable");
                for (dst, &x) in slice[ch..].iter_mut().step_by(c).zip(one.iter()) {
                    *dst = x;
                }
            }
            filter(slice);
            self.filtered.rewrite_interleaved(at, slice);
            at += frames as u64;
        }
        let done = at >= written;
        self.refilter = (!done).then_some(at);
        done
    }
}

/// Read access to both planes, from any thread. Cheap to clone (two
/// reference-counted pointers).
#[derive(Clone)]
pub struct PlanesReader {
    filtered: Reader,
    raw: Option<Reader>,
}

impl PlanesReader {
    /// The reader of `plane`. Asking for the raw plane of a stream without
    /// one gives the filtered plane, so callers need no special case (the
    /// UI disables the choice; see [`PlanesReader::has_raw`]).
    pub fn plane(&self, plane: Plane) -> &Reader {
        match (plane, &self.raw) {
            (Plane::Raw, Some(raw)) => raw,
            _ => &self.filtered,
        }
    }

    /// The filtered plane: always present, and never shorter than the raw
    /// one.
    pub fn filtered(&self) -> &Reader {
        &self.filtered
    }

    /// Whether this stream keeps raw data.
    pub fn has_raw(&self) -> bool {
        self.raw.is_some()
    }

    /// Number of channels.
    pub fn channels(&self) -> usize {
        self.filtered.channels()
    }

    /// Samples per channel written so far. Read from the filtered plane,
    /// which is written last: everything below it exists in both planes.
    pub fn written(&self) -> u64 {
        self.filtered.written()
    }

    /// Bytes of sample and pyramid memory held by both planes.
    pub fn memory_bytes(&self) -> usize {
        self.filtered.memory_bytes() + self.raw.as_ref().map_or(0, Reader::memory_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;

    /// Two channels: sample `i` is `[i, -i]`.
    fn chunk(from: u64, n: u64) -> Vec<f32> {
        (from..from + n)
            .flat_map(|i| [i as f32, -(i as f32)])
            .collect()
    }

    #[test]
    fn both_planes_hold_the_same_indices() {
        let mut p = Planes::new(2, 1_000, 300);
        let r = p.reader();
        assert!(r.has_raw());
        let raw = chunk(0, 5_000);
        // Different "filtered" data, so the test sees which plane it reads.
        let filtered: Vec<f32> = raw.iter().map(|x| x * 2.0).collect();
        for (a, b) in raw.chunks(2 * 97).zip(filtered.chunks(2 * 97)) {
            p.push(a, b);
        }
        assert_eq!(p.written(), 5_000);
        assert_eq!(r.written(), 5_000);
        assert_eq!(r.plane(Plane::Raw).written(), 5_000);

        let mut out = [0.0f32; 3];
        assert!(r.plane(Plane::Raw).read(0, 4_990, &mut out));
        assert_eq!(out, [4_990.0, 4_991.0, 4_992.0]);
        assert!(r.plane(Plane::Filtered).read(0, 4_990, &mut out));
        assert_eq!(out, [9_980.0, 9_982.0, 9_984.0]);

        // The raw plane is shorter: index 4 000 is only in the filtered one.
        assert!(!r.plane(Plane::Raw).read(1, 4_000, &mut out));
        assert!(r.plane(Plane::Filtered).read(1, 4_000, &mut out));
        assert_eq!(out[0], -8_000.0);
        assert!(r.plane(Plane::Raw).readable().start > r.filtered().readable().start);
    }

    #[test]
    fn without_raw_history_every_reader_gets_the_filtered_plane() {
        let mut p = Planes::new(2, 1_000, 0);
        let r = p.reader();
        assert!(!r.has_raw());
        p.push(&chunk(0, 10), &chunk(100, 10));
        let mut out = [0.0f32; 1];
        assert!(r.plane(Plane::Raw).read(0, 0, &mut out));
        assert_eq!(out[0], 100.0, "raw falls back to filtered");
        assert_eq!(r.memory_bytes(), r.filtered().memory_bytes());
    }

    #[test]
    fn raw_plane_doubles_the_memory() {
        let with = Planes::new(4, 22_000, 22_000).reader();
        let without = Planes::new(4, 22_000, 0).reader();
        assert_eq!(with.memory_bytes(), 2 * without.memory_bytes());
    }

    /// A causal filter with state: y = x + 0.5·y_prev, per channel.
    struct Leaky([f32; 2]);
    impl Leaky {
        fn run(&mut self, data: &mut [f32]) {
            for s in data.as_chunks_mut::<2>().0 {
                for (x, y) in s.iter_mut().zip(&mut self.0) {
                    *y = *x + 0.5 * *y;
                    *x = *y;
                }
            }
        }
    }

    #[test]
    fn refilter_equals_one_forward_pass_while_live_data_arrives() {
        let mut p = Planes::new(2, 1_000, 800);
        let r = p.reader();
        let raw = chunk(0, 5_000);
        for c in raw[..2 * 3_000].chunks(2 * 64) {
            p.push(c, c); // unfiltered so far
        }
        assert!(p.start_refilter());
        // As the ingest thread does: the new filter runs live on new
        // chunks (a fresh instance) while the re-filter catches up.
        let (mut live, mut rebuild) = (Leaky([0.0; 2]), Leaky([0.0; 2]));
        let mut fed = 3_000;
        let mut buf = Vec::new();
        while p.refiltering() {
            let c = &raw[2 * fed..2 * (fed + 50)];
            buf.clear();
            buf.extend_from_slice(c);
            live.run(&mut buf);
            p.push(c, &buf);
            fed += 50;
            if p.refilter_step(|d| rebuild.run(d)) {
                live = Leaky(rebuild.0); // the re-filter's state goes live
                // Older than the raw history (3 050 − 800): old filter kept.
                let mut v = [0.0f32];
                assert!(r.filtered().read(0, 2_249, &mut v));
                assert_eq!(v[0], 2_249.0);
            }
        }
        for c in raw[2 * fed..].chunks(2 * 64) {
            buf.clear();
            buf.extend_from_slice(c);
            live.run(&mut buf);
            p.push(c, &buf);
        }
        // Reference: one pass from where the re-filter started: the oldest
        // raw sample once the first live chunk had arrived (3 050 − 800).
        let first = 3_050 - 800;
        let mut reference = raw[2 * first..].to_vec();
        Leaky([0.0; 2]).run(&mut reference);
        let readable = r.filtered().readable();
        let mut out = vec![0.0f32; (readable.end - readable.start) as usize];
        let skip = (readable.start as usize - first) * 2;
        for ch in 0..2 {
            assert!(r.filtered().read(ch, readable.start, &mut out));
            let want: Vec<f32> = reference[skip..]
                .iter()
                .skip(ch)
                .step_by(2)
                .copied()
                .collect();
            assert_eq!(out, want, "channel {ch}");
        }
    }

    #[test]
    fn refilter_needs_a_raw_plane_and_does_not_allocate() {
        let mut p = Planes::new(4, 1_000, 0);
        assert!(!p.start_refilter());
        assert!(p.refilter_step(|_| {}));

        let mut p = Planes::new(100, 22_000, 22_000);
        let data = vec![1.0f32; 100 * 220];
        for _ in 0..200 {
            p.push(&data, &data);
        }
        assert!(p.start_refilter());
        let mut steps = 0;
        assert_no_alloc(|| {
            while !p.refilter_step(|d| d.iter_mut().for_each(|x| *x *= 2.0)) {
                steps += 1;
            }
        });
        assert!(steps > 10, "{steps} slices");
    }

    #[test]
    fn push_does_not_allocate() {
        let mut p = Planes::new(100, 22_000, 22_000);
        let data = vec![1.0f32; 100 * 220];
        p.push(&data, &data);
        assert_no_alloc(|| {
            for _ in 0..300 {
                p.push(&data, &data); // wraps both rings several times
            }
        });
    }
}

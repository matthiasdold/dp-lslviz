//! The recent events of a marker stream: `(time, label)` pairs.
//!
//! Marker streams are irregular (an event now and then), usually strings
//! ("stim", "trial 12 start"). Every time-series tile draws the markers of
//! its visible time span each frame, so this is history that several readers
//! read, like the sample store, and it uses the same pattern: **one writer**
//! (the marker stream's ingest thread), **lock-free readers**, a fixed ring
//! of atomics published through a counter. Memory is fixed (≈ 0.5 MB per
//! stream), however long the session runs.
//!
//! Labels are kept up to [`LABEL_MAX`] bytes, cut at a character boundary.
//! Times are on this machine's clock (timestamp plus clock offset), like
//! the time maps of the sample streams, so markers line up with traces.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

/// Longest label kept, in bytes (UTF-8).
pub const LABEL_MAX: usize = 120;
/// Events kept per stream: far more than 20 s of markers normally holds.
const CAP: u64 = 2048;
const WORDS: usize = LABEL_MAX / 8;

/// One event, as atomics: the label is packed 8 bytes per `AtomicU64`.
struct Slot {
    t: AtomicU64,
    len: AtomicU32,
    label: [AtomicU64; WORDS],
}

struct Shared {
    slots: Box<[Slot]>,
    /// Events written so far. Published with `Release`.
    count: AtomicU64,
    /// Index + 1 of the event being written; announced *before* writing
    /// (seqlock pattern, as in the store: a reader that read a slot while
    /// it was overwritten sees this and drops the event).
    writing: AtomicU64,
}

/// The writing side. Lives on the marker stream's ingest thread.
pub struct MarkerWriter {
    shared: Arc<Shared>,
    count: u64,
}

impl Default for MarkerWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkerWriter {
    pub fn new() -> MarkerWriter {
        let slots = (0..CAP)
            .map(|_| Slot {
                t: AtomicU64::new(0),
                len: AtomicU32::new(0),
                label: std::array::from_fn(|_| AtomicU64::new(0)),
            })
            .collect();
        MarkerWriter {
            shared: Arc::new(Shared {
                slots,
                count: AtomicU64::new(0),
                writing: AtomicU64::new(0),
            }),
            count: 0,
        }
    }

    /// A reader for other threads.
    pub fn reader(&self) -> MarkerLog {
        MarkerLog {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Adds an event at time `t` (this machine's clock). The label is cut to
    /// [`LABEL_MAX`] bytes at a character boundary.
    ///
    /// No allocation, no lock.
    pub fn push(&mut self, t: f64, label: &str) {
        let mut end = label.len().min(LABEL_MAX);
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        let mut bytes = [0u8; LABEL_MAX];
        bytes[..end].copy_from_slice(&label.as_bytes()[..end]);

        let sh = &*self.shared;
        let slot = &sh.slots[(self.count % CAP) as usize];
        // Announce, then write (the Release fence keeps the announcement
        // before the stores below).
        sh.writing.store(self.count + 1, Ordering::Relaxed);
        fence(Ordering::Release);
        slot.t.store(t.to_bits(), Ordering::Relaxed);
        slot.len.store(end as u32, Ordering::Relaxed);
        for (word, chunk) in slot.label.iter().zip(bytes.as_chunks::<8>().0) {
            word.store(u64::from_le_bytes(*chunk), Ordering::Relaxed);
        }
        self.count += 1;
        sh.count.store(self.count, Ordering::Release);
    }
}

/// Read access to a marker stream's recent events. Cheap to clone.
#[derive(Clone)]
pub struct MarkerLog {
    shared: Arc<Shared>,
}

impl MarkerLog {
    /// Events received so far.
    pub fn count(&self) -> u64 {
        self.shared.count.load(Ordering::Acquire)
    }

    /// Calls `f(t, label)` for every event with `t` in `range`, newest
    /// first. Stops at the first event older than `range.start − 10 s`, so
    /// slightly out-of-order events are still found but old history isn't
    /// scanned.
    pub fn for_each_in(&self, range: Range<f64>, mut f: impl FnMut(f64, &str)) {
        let sh = &*self.shared;
        let hi = sh.count.load(Ordering::Acquire);
        let lo = hi.saturating_sub(CAP);
        let mut bytes = [0u8; LABEL_MAX];
        for k in (lo..hi).rev() {
            let slot = &sh.slots[(k % CAP) as usize];
            let t = f64::from_bits(slot.t.load(Ordering::Relaxed));
            let len = (slot.len.load(Ordering::Relaxed) as usize).min(LABEL_MAX);
            for (word, chunk) in slot.label.iter().zip(bytes.as_chunks_mut::<8>().0) {
                *chunk = word.load(Ordering::Relaxed).to_le_bytes();
            }
            // Overwritten while we read it (event k + CAP)? Then this and
            // every older slot are newer events: stop.
            fence(Ordering::Acquire);
            if sh.writing.load(Ordering::Relaxed) > k + CAP {
                return;
            }
            if t < range.start - 10.0 {
                return;
            }
            if range.contains(&t)
                && let Ok(label) = std::str::from_utf8(&bytes[..len])
            {
                f(t, label);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;

    fn collect(log: &MarkerLog, range: Range<f64>) -> Vec<(f64, String)> {
        let mut v = Vec::new();
        log.for_each_in(range, |t, l| v.push((t, l.to_string())));
        v
    }

    #[test]
    fn finds_events_in_a_time_range_newest_first() {
        let mut w = MarkerWriter::new();
        let log = w.reader();
        for k in 0..10 {
            w.push(k as f64, &format!("ev {k}"));
        }
        assert_eq!(log.count(), 10);
        let got = collect(&log, 3.0..6.0);
        assert_eq!(
            got,
            vec![
                (5.0, "ev 5".into()),
                (4.0, "ev 4".into()),
                (3.0, "ev 3".into())
            ]
        );
    }

    #[test]
    fn long_labels_are_cut_at_a_character_boundary() {
        let mut w = MarkerWriter::new();
        let log = w.reader();
        // 119 ASCII bytes + 'ü' (2 bytes) would end at 121: cut before it.
        let label = format!("{}ü", "a".repeat(119));
        w.push(1.0, &label);
        let got = collect(&log, 0.0..2.0);
        assert_eq!(got[0].1, "a".repeat(119));
        w.push(2.0, "stim ü");
        assert_eq!(collect(&log, 2.0..3.0)[0].1, "stim ü");
    }

    #[test]
    fn wraps_and_does_not_allocate() {
        let mut w = MarkerWriter::new();
        let log = w.reader();
        let mut seen = 0;
        assert_no_alloc(|| {
            for k in 0..3 * CAP {
                w.push(k as f64, "stim");
            }
            log.for_each_in(0.0..f64::INFINITY, |_, l| {
                assert_eq!(l, "stim");
                seen += 1;
            });
        });
        assert_eq!(seen, CAP, "the newest CAP events are kept");
    }

    #[test]
    fn concurrent_reader_never_sees_torn_events() {
        // Each event's label is its time, written in digits: a torn read
        // would pair a time with another event's label.
        let mut w = MarkerWriter::new();
        let log = w.reader();
        let total = 200_000u64;
        let reader = std::thread::spawn(move || {
            let mut checks = 0u64;
            while log.count() < total {
                log.for_each_in(0.0..f64::INFINITY, |t, l| {
                    assert_eq!(l, format!("{t}"), "torn event");
                    checks += 1;
                });
            }
            checks
        });
        for k in 0..total {
            w.push(k as f64, &format!("{}", k as f64));
        }
        assert!(reader.join().expect("reader panicked") > 0);
    }
}

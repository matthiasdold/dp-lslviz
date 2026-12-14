//! Detecting lost and repeated samples of a regular stream from timestamps.
//!
//! Feed it the stream's **raw** timestamps (the source's own clock, before
//! any clock-offset correction). There, consecutive samples are one period
//! apart, so a single lost sample is unambiguous even at 22 kHz (45 µs).
//! Clock-corrected timestamps are not suitable: the correction is
//! re-estimated every few seconds and can move by more than half a period.

/// Counts lost samples (gaps) and backward steps in a regular stream.
#[derive(Clone, Debug)]
pub struct GapCounter {
    period: f64,
    prev: Option<f64>,
    /// Samples missing between consecutive timestamps, in total.
    pub missing: u64,
    /// Times a timestamp went backwards or repeated (duplicates, clock jumps).
    pub backsteps: u64,
}

impl GapCounter {
    /// For a stream with `rate` samples per second (must be > 0).
    pub fn new(rate: f64) -> Self {
        GapCounter {
            period: 1.0 / rate,
            prev: None,
            missing: 0,
            backsteps: 0,
        }
    }

    /// Checks the next timestamps (in order, possibly a whole chunk).
    ///
    /// A step of more than 1.5 periods means `round(step) − 1` lost samples;
    /// less than half a period means a repeat or a backward jump. The margins
    /// absorb ordinary timing jitter of real sources.
    ///
    /// **Hot path:** no allocation, one comparison per sample.
    pub fn feed(&mut self, timestamps: &[f64]) {
        for &t in timestamps {
            if let Some(p) = self.prev {
                let steps = (t - p) / self.period;
                if steps > 1.5 {
                    self.missing += steps.round() as u64 - 1;
                } else if steps < 0.5 {
                    self.backsteps += 1;
                }
            }
            self.prev = Some(t);
        }
    }

    /// Forgets the previous timestamp, e.g. after the stream was lost and
    /// recovered (the pause is not a gap in the data).
    pub fn reset(&mut self) {
        self.prev = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;

    /// Timestamps of a 22 kHz stream starting at a large LSL clock value.
    fn stamps(indices: impl Iterator<Item = u64>) -> Vec<f64> {
        indices
            .map(|i| 17_730.293926159 + i as f64 / 22_000.0)
            .collect()
    }

    #[test]
    fn continuous_stream_has_no_gaps_across_chunks() {
        let mut g = GapCounter::new(22_000.0);
        let ts = stamps(0..100_000);
        for chunk in ts.chunks(220) {
            g.feed(chunk);
        }
        assert_eq!((g.missing, g.backsteps), (0, 0));
    }

    #[test]
    fn counts_single_and_multiple_lost_samples() {
        let mut g = GapCounter::new(22_000.0);
        // Sample 10 lost, then 50..53 lost (4 samples).
        g.feed(&stamps((0..10).chain(11..50).chain(54..100)));
        assert_eq!((g.missing, g.backsteps), (5, 0));
    }

    #[test]
    fn counts_repeats_and_ignores_jitter() {
        let mut g = GapCounter::new(1_000.0);
        // ±30 % jitter of a 1 ms period is not a gap.
        g.feed(&[0.000, 0.0013, 0.0019, 0.0030]);
        assert_eq!((g.missing, g.backsteps), (0, 0));
        g.feed(&[0.0030]); // repeated timestamp
        assert_eq!(g.backsteps, 1);
        g.reset();
        g.feed(&[5.0]); // after a reset the pause doesn't count
        assert_eq!(g.missing, 0);
    }

    #[test]
    fn feed_does_not_allocate() {
        let mut g = GapCounter::new(22_000.0);
        let ts = stamps(0..2_200);
        assert_no_alloc(|| g.feed(&ts));
    }
}

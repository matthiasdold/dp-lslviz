//! Reading an indexed XDF file for playback: the file's time line and the
//! feeder that hands out the samples due at a position.
//!
//! Positions are seconds from the start of the file on the recorder's clock:
//! each stream's timestamps are first mapped with its clock-offset fit (as
//! pyxdf does), so streams recorded from different machines line up.

use std::fs::File;
use std::ops::Range;

use lslviz_xdf::{ClockFit, SampleBlock, SampleReader, Stream, XdfFile};

/// The file's time line: where it starts and how long it is, and the
/// mapping between stream timestamps and positions.
#[derive(Clone, Debug)]
pub struct Timeline {
    /// Recorder-clock time of position 0: the earliest first sample.
    pub start: f64,
    /// Seconds from the earliest first to the latest last sample.
    pub duration: f64,
    /// Clock-offset fit per stream (index into `XdfFile::streams`).
    fits: Vec<Option<ClockFit>>,
}

/// First and last timestamp of a stream (its own clock), from the index.
fn span(s: &Stream) -> Option<(f64, f64)> {
    let first = s.chunks.iter().find_map(|c| c.first_timestamp)?;
    let last_chunk = s
        .chunks
        .iter()
        .rev()
        .find(|c| c.first_timestamp.is_some())?;
    let n = f64::from(last_chunk.n_samples.max(1) - 1);
    let estimate = last_chunk.first_timestamp? + n / s.info.nominal_srate.max(f64::MIN_POSITIVE);
    let last = s
        .footer
        .as_ref()
        .and_then(|f| f.last_timestamp)
        .unwrap_or(if s.info.is_regular() {
            estimate
        } else {
            last_chunk.first_timestamp?
        });
    Some((first, last.max(first)))
}

impl Timeline {
    pub fn new(file: &XdfFile) -> Timeline {
        let fits: Vec<Option<ClockFit>> = file.streams.iter().map(Stream::clock_fit).collect();
        let map = |i: usize, t: f64| fits[i].map_or(t, |f| f.apply(t));
        let (mut start, mut end) = (f64::INFINITY, f64::NEG_INFINITY);
        for (i, s) in file.streams.iter().enumerate() {
            if let Some((a, b)) = span(s) {
                start = start.min(map(i, a));
                end = end.max(map(i, b));
            }
        }
        if !start.is_finite() {
            (start, end) = (0.0, 0.0);
        }
        Timeline {
            start,
            duration: end - start,
            fits,
        }
    }

    /// Position of timestamp `t` of stream `stream` (index into
    /// `XdfFile::streams`).
    pub fn position(&self, stream: usize, t: f64) -> f64 {
        let fit = self.fits.get(stream).copied().flatten();
        fit.map_or(t, |f| f.apply(t)) - self.start
    }

    /// The timestamp of stream `stream` at position `pos` (the inverse of
    /// [`Timeline::position`]; the fit is linear, so solved exactly).
    pub fn stream_time(&self, stream: usize, pos: f64) -> f64 {
        let t = pos + self.start;
        match self.fits.get(stream).copied().flatten() {
            // t = s + o0 + slope·(s − t0)  ⇒  s = (t − o0 + slope·t0) / (1 + slope)
            Some(f) => (t - f.offset0 + f.slope * f.t0) / (1.0 + f.slope),
            None => t,
        }
    }

    /// Duration of one stream (seconds), for display.
    pub fn stream_duration(&self, file: &XdfFile, stream: usize) -> f64 {
        span(&file.streams[stream]).map_or(0.0, |(a, b)| b - a)
    }
}

/// Samples of one stream that are due, handed to the feeder's sink.
pub struct Segment<'a> {
    /// Which of the selected streams (index into the feeder's selection).
    pub slot: usize,
    /// The decoded chunk the samples are in.
    pub block: &'a SampleBlock,
    /// The due samples of `block`.
    pub samples: Range<usize>,
    /// Their positions (one per sample in `samples`).
    pub positions: &'a [f64],
}

/// One selected stream's place in the file.
struct Cursor {
    /// Index into `XdfFile::streams`.
    stream: usize,
    /// Next chunk to decode.
    next_chunk: usize,
    block: SampleBlock,
    /// Position of each sample in `block`.
    positions: Vec<f64>,
    /// Next sample of `block` to hand out.
    at: usize,
    /// No chunks left.
    done: bool,
}

/// Hands out the samples of the selected streams that are due, in time
/// order per stream. Decodes one chunk at a time per stream; all buffers
/// are reused, so feeding allocates nothing once they have grown.
pub struct Feeder {
    reader: SampleReader<File>,
    cursors: Vec<Cursor>,
}

impl Feeder {
    /// A feeder for `selected` (indices into `file.streams`), at position 0.
    pub fn new(
        file: &XdfFile,
        timeline: &Timeline,
        selected: &[usize],
    ) -> lslviz_xdf::Result<Feeder> {
        let mut f = Feeder {
            reader: file.sample_reader()?,
            cursors: selected
                .iter()
                .map(|&stream| Cursor {
                    stream,
                    next_chunk: 0,
                    block: SampleBlock::new(),
                    positions: Vec::new(),
                    at: 0,
                    done: false,
                })
                .collect(),
        };
        f.seek(file, timeline, 0.0)?;
        Ok(f)
    }

    /// Continues from position `pos`: the first sample at or after it.
    pub fn seek(
        &mut self,
        file: &XdfFile,
        timeline: &Timeline,
        pos: f64,
    ) -> lslviz_xdf::Result<()> {
        for c in &mut self.cursors {
            let s = &file.streams[c.stream];
            c.next_chunk = s.chunk_index_at(timeline.stream_time(c.stream, pos));
            c.done = false;
            c.block.timestamps.clear();
            c.positions.clear();
            c.at = 0;
            // Skip the samples before `pos`. Usually within the first chunk;
            // chunks without a stored timestamp can make the index search
            // land earlier, hence the loop.
            loop {
                load_next(&mut self.reader, file, timeline, c)?;
                c.at = c.positions.partition_point(|&p| p < pos);
                if c.done || c.at < c.block.len() {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Calls `sink` with every sample that is due at position `due` and
    /// not handed out yet.
    ///
    /// **Hot path** (every 10 ms while playing): no allocation once the
    /// buffers have grown to the file's largest chunk.
    pub fn feed(
        &mut self,
        file: &XdfFile,
        timeline: &Timeline,
        due: f64,
        mut sink: impl FnMut(Segment<'_>),
    ) -> lslviz_xdf::Result<()> {
        for (slot, c) in self.cursors.iter_mut().enumerate() {
            while !c.done {
                if c.at >= c.block.len() {
                    load_next(&mut self.reader, file, timeline, c)?;
                    continue;
                }
                let end = c.at + c.positions[c.at..].partition_point(|&p| p <= due);
                if end > c.at {
                    sink(Segment {
                        slot,
                        block: &c.block,
                        samples: c.at..end,
                        positions: &c.positions[c.at..end],
                    });
                    c.at = end;
                }
                if end < c.block.len() {
                    break; // the rest is not due yet
                }
            }
        }
        Ok(())
    }

    /// Every selected stream has been handed out completely.
    pub fn finished(&self) -> bool {
        self.cursors.iter().all(|c| c.done)
    }
}

/// Decodes the cursor's next chunk (or marks it done).
fn load_next(
    reader: &mut SampleReader<File>,
    file: &XdfFile,
    timeline: &Timeline,
    c: &mut Cursor,
) -> lslviz_xdf::Result<()> {
    let s = &file.streams[c.stream];
    let Some(entry) = s.chunks.get(c.next_chunk) else {
        c.done = true;
        return Ok(());
    };
    reader.read_chunk(&s.info, entry, &mut c.block)?;
    c.next_chunk += 1;
    c.at = 0;
    c.positions.clear();
    // A sample without any usable timestamp keeps the previous position, so
    // it is sent with its neighbour instead of stalling the stream.
    let mut last = c.positions.last().copied().unwrap_or(f64::NEG_INFINITY);
    for &t in &c.block.timestamps {
        let p = if t.is_finite() {
            timeline.position(c.stream, t)
        } else {
            last
        };
        last = p;
        c.positions.push(p);
    }
    Ok(())
}

/// The marker events of the file's string streams, as `(position, label)`
/// pairs in time order (at most `max`): the ticks on the seek bar.
pub fn markers(
    file: &XdfFile,
    timeline: &Timeline,
    max: usize,
) -> lslviz_xdf::Result<Vec<(f64, String)>> {
    let mut out = Vec::new();
    let mut reader = file.sample_reader()?;
    let mut block = SampleBlock::new();
    for (i, s) in file.streams.iter().enumerate() {
        if s.info.format != lslviz_xdf::ChannelFormat::String {
            continue;
        }
        for entry in &s.chunks {
            reader.read_chunk(&s.info, entry, &mut block)?;
            for (k, &t) in block.timestamps.iter().enumerate() {
                if out.len() >= max {
                    break;
                }
                let label = block.string(k, 0).unwrap_or_default().to_string();
                out.push((timeline.position(i, t), label));
            }
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lslviz_testutil::assert_no_alloc;
    use lslviz_xdf::writer::{strings, values};
    use lslviz_xdf::{SampleData, XdfWriter};
    use std::path::PathBuf;

    /// A file on disk that is removed when dropped.
    pub(crate) struct TempXdf(pub PathBuf);
    impl TempXdf {
        pub fn new(name: &str, bytes: Vec<u8>) -> TempXdf {
            let path = std::env::temp_dir()
                .join(format!("lslviz-replay-{name}-{}.xdf", std::process::id()));
            std::fs::write(&path, bytes).expect("write temp file");
            TempXdf(path)
        }
    }
    impl Drop for TempXdf {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Stream 1: 2 ch float32 @ 100 Hz from t = 50, 3 s in chunks of 10
    /// samples, value = sample index. Stream 2: markers at 50.5 and 51.5,
    /// recorded on a clock that is 0.25 s behind (clock offset +0.25).
    pub(crate) fn example(name: &str) -> TempXdf {
        let mut w = XdfWriter::new();
        w.stream_header(1, "Sig", "EEG", "float32", 100.0, &["A", "B"]);
        w.stream_header(2, "Mk", "Markers", "string", 0.0, &["m"]);
        for chunk in 0..30 {
            let samples: Vec<_> = (0..10)
                .map(|k| {
                    let i = chunk * 10 + k;
                    let t = (k == 0).then_some(50.0 + i as f64 / 100.0);
                    (t, values(&[i as f32, -(i as f32)]))
                })
                .collect();
            w.samples(1, &samples);
        }
        w.samples(2, &[(Some(50.25), strings(&["a"]))]);
        w.samples(2, &[(Some(51.25), strings(&["b"]))]);
        w.clock_offset(2, 50.0, 0.25);
        w.clock_offset(2, 53.0, 0.25);
        TempXdf::new(name, w.into_bytes())
    }

    /// Feeds up to `due` and collects (slot, first value, position) per sample.
    fn feed(f: &mut Feeder, file: &XdfFile, tl: &Timeline, due: f64) -> Vec<(usize, String, f64)> {
        let mut got = Vec::new();
        f.feed(file, tl, due, |seg| {
            for (k, &p) in seg.samples.clone().zip(seg.positions) {
                let v = match &seg.block.data {
                    SampleData::Float32(v) => v[k * 2].to_string(),
                    SampleData::Strings { .. } => seg.block.string(k, 0).unwrap_or("?").to_string(),
                    _ => "?".into(),
                };
                got.push((seg.slot, v, p));
            }
        })
        .expect("feed");
        got
    }

    #[test]
    fn timeline_uses_clock_offsets() {
        let x = example("timeline_uses_clock_offsets");
        let file = XdfFile::open(&x.0).expect("open");
        let tl = Timeline::new(&file);
        assert_eq!(tl.start, 50.0);
        assert!((tl.duration - 2.99).abs() < 1e-9, "{}", tl.duration);
        // Marker "a" at 50.25 on its clock = 50.5 on the recorder's.
        assert!((tl.position(1, 50.25) - 0.5).abs() < 1e-9);
        assert!((tl.stream_time(1, 0.5) - 50.25).abs() < 1e-9);
        let m = markers(&file, &tl, 100).expect("markers");
        let labels: Vec<_> = m
            .iter()
            .map(|(p, l)| (format!("{p:.2}"), l.as_str()))
            .collect();
        assert_eq!(labels, [("0.50".into(), "a"), ("1.50".into(), "b")]);
    }

    #[test]
    fn feeds_what_is_due_in_order_and_seeks() {
        let x = example("feeds_what_is_due_in_order_and_seeks");
        let file = XdfFile::open(&x.0).expect("open");
        let tl = Timeline::new(&file);
        let mut f = Feeder::new(&file, &tl, &[0, 1]).expect("feeder");
        let got = feed(&mut f, &file, &tl, 0.045);
        let values: Vec<_> = got.iter().map(|g| g.1.as_str()).collect();
        assert_eq!(values, ["0", "1", "2", "3", "4"]);
        // Across chunk boundaries, and the marker once it is due.
        let got = feed(&mut f, &file, &tl, 0.5);
        assert_eq!(got.first().map(|g| g.1.as_str()), Some("5"));
        assert_eq!(got.iter().filter(|g| g.0 == 0).count(), 46); // 5..=50
        assert!(got.iter().any(|g| g.0 == 1 && g.1 == "a"));
        assert!(feed(&mut f, &file, &tl, 0.5).is_empty(), "nothing twice");

        // Seek back into the middle of a chunk.
        f.seek(&file, &tl, 1.234).expect("seek");
        let got = feed(&mut f, &file, &tl, 1.26);
        let values: Vec<_> = got
            .iter()
            .filter(|g| g.0 == 0)
            .map(|g| g.1.as_str())
            .collect();
        assert_eq!(values, ["124", "125", "126"]);
        // To the end.
        let got = feed(&mut f, &file, &tl, 10.0);
        assert_eq!(
            got.iter().rfind(|g| g.0 == 0).map(|g| g.1.as_str()),
            Some("299")
        );
        assert!(got.iter().any(|g| g.1 == "b"));
        assert!(f.finished());
    }

    #[test]
    fn feeding_does_not_allocate_once_warm() {
        let x = example("feeding_does_not_allocate_once_warm");
        let file = XdfFile::open(&x.0).expect("open");
        let tl = Timeline::new(&file);
        let mut f = Feeder::new(&file, &tl, &[0]).expect("feeder");
        let mut n = 0;
        f.feed(&file, &tl, 0.2, |s| n += s.samples.len())
            .expect("feed");
        assert_no_alloc(|| {
            let mut due = 0.2;
            while !f.finished() {
                due += 0.01;
                f.feed(&file, &tl, due, |s| n += s.samples.len())
                    .expect("feed");
            }
        });
        assert_eq!(n, 300);
    }
}

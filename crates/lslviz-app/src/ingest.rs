//! One subscribed LSL stream: its ingest thread, its sample store and live
//! statistics. Used by the window and by `dp-lslviz monitor`.
//!
//! ```text
//! ingest thread ── Inlet::pull_chunk_f32 ──► Planes::push ──► raw + filtered planes
//!       │                                          PlanesReader ◄── UI / printer
//!       └── Stats (atomics) ◄── UI / printer
//! ```
//!
//! The thread and its owner share only atomics and the store, so nothing
//! ever waits on a lock. The thread blocks inside liblsl (`pull` with a
//! timeout), so an idle stream costs no CPU.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lslviz_core::{GapCounter, Planes, PlanesReader};
use lslviz_lsl::{ChannelDesc, Inlet, Lsl, LslError, StreamInfo};

/// Stream properties as plain values, for display.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamMeta {
    pub name: String,
    pub stream_type: String,
    pub channels: usize,
    pub rate: f64,
    pub hostname: String,
    pub source_id: String,
    /// Unique id of this stream instance (changes when the source restarts).
    pub uid: String,
}

impl StreamMeta {
    pub fn of(info: &StreamInfo) -> StreamMeta {
        StreamMeta {
            name: info.name(),
            stream_type: info.stream_type(),
            channels: info.channel_count(),
            rate: info.nominal_srate(),
            hostname: info.hostname(),
            source_id: info.source_id(),
            uid: info.uid(),
        }
    }

    /// Regular-rate numeric streams can be shown as traces (markers: M7).
    pub fn is_trace(&self, info: &StreamInfo) -> bool {
        info.channel_format().is_numeric() && self.rate > 0.0
    }
}

/// Counters written by the ingest thread, read by anyone.
/// `f64` values are stored as their bits in `AtomicU64` (there is no
/// `AtomicF64`). Each value is computed completely by the ingest thread and
/// stored in one go; Relaxed is enough because each value stands on its own.
pub struct Stats {
    pub samples: AtomicU64,
    pub missing: AtomicU64,
    pub backsteps: AtomicU64,
    latency: AtomicU64,
    offset: AtomicU64,
    pub lost: AtomicBool,
}

impl Stats {
    fn new() -> Self {
        Stats {
            samples: AtomicU64::new(0),
            missing: AtomicU64::new(0),
            backsteps: AtomicU64::new(0),
            latency: AtomicU64::new(f64::NAN.to_bits()),
            offset: AtomicU64::new(f64::NAN.to_bits()),
            lost: AtomicBool::new(false),
        }
    }
    /// Seconds from the newest sample's timestamp to its arrival here.
    pub fn latency(&self) -> f64 {
        f64::from_bits(self.latency.load(Ordering::Relaxed))
    }
    /// Current clock offset to the source, in seconds.
    pub fn offset(&self) -> f64 {
        f64::from_bits(self.offset.load(Ordering::Relaxed))
    }
    fn set(a: &AtomicU64, v: f64) {
        a.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// A running subscription. Dropping it stops the ingest thread without
/// waiting for it (the thread notices within 0.2 s and cleans up on its
/// own), so the UI thread never blocks. Use [`Subscription::finish`] to wait
/// and get the thread's error, as the terminal monitor does.
pub struct Subscription {
    pub meta: StreamMeta,
    /// The stream's history: raw and filtered planes.
    pub store: PlanesReader,
    pub stats: Arc<Stats>,
    /// Channel labels and types, set once by the ingest thread after it
    /// connects (they only come with the full metadata, which needs a
    /// blocking liblsl call). Empty if the stream has none.
    ///
    /// `OnceLock` is a cell that can be written once and read any number of
    /// times. Reading (`get`) is one atomic load and never waits, so the UI
    /// thread may poll it every frame. (Python analogy: an attribute that
    /// starts as `None` and is assigned exactly once.)
    pub channels: Arc<OnceLock<Vec<ChannelDesc>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Subscription {
    /// Creates the store (`history_s` seconds of filtered and
    /// `raw_history_s` seconds of raw data; 0 = no raw plane) and starts the
    /// ingest thread.
    /// `meta` is [`StreamMeta::of`] `info`, read beforehand (the window
    /// reads it on the discovery thread, so it never calls liblsl itself).
    ///
    /// `Arc` (atomically reference-counted pointer) lets the thread and this
    /// struct share `Stats` and the stop flag; whoever finishes last frees
    /// them. Python analogy: two variables referring to the same object.
    pub fn start(
        lsl: &Lsl,
        info: StreamInfo,
        meta: StreamMeta,
        history_s: f64,
        raw_history_s: f64,
    ) -> Result<Subscription> {
        let samples = |s: f64| (s * meta.rate).ceil() as usize;
        let raw = if raw_history_s > 0.0 {
            samples(raw_history_s).max(1)
        } else {
            0
        };
        let planes = Planes::new(meta.channels, samples(history_s).max(1), raw);
        let store = planes.reader();
        let stats = Arc::new(Stats::new());
        let stop = Arc::new(AtomicBool::new(false));
        let channels = Arc::new(OnceLock::new());
        let thread = {
            let (lsl, stats, stop) = (lsl.clone(), Arc::clone(&stats), Arc::clone(&stop));
            let descs = Arc::clone(&channels);
            let name = meta.name.clone();
            // Named threads show up in log records, debuggers, profilers
            // and `top -H`.
            std::thread::Builder::new()
                .name(format!("ingest {name}"))
                .spawn(move || {
                    ingest(&lsl, &info, planes, &stop, &stats, &descs)
                        .with_context(|| format!("ingest of {name}"))
                })
                .context("cannot start ingest thread")?
        };
        Ok(Subscription {
            meta,
            store,
            stats,
            channels,
            stop,
            thread: Some(thread),
        })
    }

    /// True once the ingest thread has ended (only on errors or `stop`).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread, waits for it and returns its result.
    pub fn finish(mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        match self.thread.take() {
            Some(t) => t.join().expect("ingest thread panicked"),
            None => Ok(()),
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How often the ingest thread refreshes the clock offset.
const OFFSET_INTERVAL: Duration = Duration::from_secs(5);

/// The ingest thread. **Hot path** inside the loop: no allocation (buffers
/// are made once, before it); logging only on state changes.
fn ingest(
    lsl: &Lsl,
    info: &StreamInfo,
    mut planes: Planes,
    stop: &AtomicBool,
    stats: &Stats,
    channels: &OnceLock<Vec<ChannelDesc>>,
) -> Result<()> {
    let c = info.channel_count();
    let rate = info.nominal_srate();
    let name = info.name();
    // A few seconds of buffering in liblsl (AGENTS.md). No post-processing:
    // we get the source's raw timestamps, where consecutive samples are
    // exactly one period apart, so lost samples are unambiguous. The clock
    // offset to this machine is fetched separately and applied by us (as the
    // viewer's time mapping will), instead of liblsl rewriting every
    // timestamp with an estimate that changes every few seconds.
    let mut inlet = Inlet::new(info, 5, true)?;
    inlet.open(5.0)?;
    let descs = inlet.full_info(2.0).map_or_else(
        |e| {
            log::warn!("{name}: no channel metadata ({e}); numbering channels");
            Vec::new()
        },
        |full| full.channels(),
    );
    // Only this thread sets it, once, so `set` cannot fail here.
    let _ = channels.set(descs);
    let mut offset = inlet.time_correction(2.0).unwrap_or_else(|e| {
        log::warn!("{name}: no clock offset yet ({e}); assuming 0");
        0.0
    });
    Stats::set(&stats.offset, offset);
    log::info!(
        "{name}: subscribed, {c} ch @ {rate} Hz, clock offset {:.1} µs",
        offset * 1e6
    );
    let mut was_lost = false;
    let mut next_offset = Instant::now() + OFFSET_INTERVAL;
    let mut gaps = GapCounter::new(rate);
    let max = ((rate * 0.1) as usize).max(64); // up to 100 ms per pull
    let mut data = vec![0.0f32; max * c];
    let mut ts = vec![0.0f64; max];
    while !stop.load(Ordering::Relaxed) {
        let n = match inlet.pull_chunk_f32(&mut data, &mut ts, 0.2) {
            Ok(n) => n,
            Err(LslError::Lost) => {
                if !was_lost {
                    log::warn!("{name}: connection lost, waiting for the source to return");
                    was_lost = true;
                }
                stats.lost.store(true, Ordering::Relaxed);
                gaps.reset(); // the pause while reconnecting is not a gap
                continue; // `recover` reconnects in the background
            }
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            continue; // timeout: nothing arrived in 200 ms
        }
        let chunk = &data[..n * c];
        // No filters yet (M9): both planes get the same data. Then the
        // filtered plane gets the DSP output of this chunk instead.
        planes.push(chunk, chunk);
        gaps.feed(&ts[..n]);
        stats.samples.fetch_add(n as u64, Ordering::Relaxed);
        stats.missing.store(gaps.missing, Ordering::Relaxed);
        stats.backsteps.store(gaps.backsteps, Ordering::Relaxed);
        Stats::set(&stats.latency, lsl.local_clock() - (ts[n - 1] + offset));
        stats.lost.store(false, Ordering::Relaxed);
        if was_lost {
            log::info!("{name}: recovered");
            was_lost = false;
        }
        if Instant::now() >= next_offset {
            // liblsl re-estimates the offset in the background; this returns
            // the latest estimate (the short timeout only matters at start).
            if let Ok(o) = inlet.time_correction(0.1) {
                log::debug!("{name}: clock offset {:.1} µs", o * 1e6);
                offset = o;
                Stats::set(&stats.offset, o);
            }
            next_offset += OFFSET_INTERVAL;
        }
    }
    log::debug!("{name}: unsubscribed");
    Ok(())
}

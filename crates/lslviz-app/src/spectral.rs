//! The spectral thread (M10): PSD and TFR for the channels that PSD and TFR
//! tiles show.
//!
//! One background thread serves every spectral tile. Each tile asks for a
//! *job* ([`Spectral::submit`]) and gets a [`Handle`] back. The thread
//! reads the job's channels straight from the stream's history, like any
//! other reader (02 Architecture §3), so ingest does no extra work, and
//! sends results back as [`Frame`]s.
//!
//! - **PSD:** Welch's method, incrementally: each new segment (50 %
//!   overlap) is transformed once and folded into an exponential average.
//! - **TFR:** the channel is low-passed and downsampled to ≈ 4 × the
//!   highest frequency shown, then a short-time Fourier transform gives
//!   one column (in dB) per hop. A new job first computes the whole
//!   history, so the tile is filled at once.
//!
//! **Light footprint.**
//! - The thread wakes 20 times a second while some tile is shown, twice
//!   a second while none is, and not at all without jobs.
//! - A job only computes while its tile is drawn: the tile calls
//!   [`Handle::touch`] every frame, and the job pauses 2 s after the last
//!   touch. That covers a minimized window, the Playback tab and a frozen
//!   view. A paused TFR catches up from the history when it resumes.
//! - Nothing allocates once a job is set up: results travel in a fixed
//!   pool of frames that the UI hands back after reading them.
//!
//! **Transport.** Two bounded std channels per job (`sync_channel`): one
//! carries full frames to the UI, the other returns them empty. Neither
//! side ever waits: both use `try_send` / `try_recv`, and a full or empty
//! channel just means "skip this time". (Python analogy: two
//! `queue.Queue(maxsize=8)` used only with `put_nowait` / `get_nowait`,
//! passing the same 8 buffers back and forth.)

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lslviz_core::{Plane, PlanesReader, Reader, TimeMap};
use lslviz_dsp::spectrum::{Decimator, Periodogram, Welch, fft_len};

use crate::ingest::Stats;

/// Wake-up period while some job is active (UI.md: spectra at 10–20 Hz).
const TICK: Duration = Duration::from_millis(50);
/// Wake-up period while every job is paused.
const IDLE_TICK: Duration = Duration::from_millis(500);
/// A job pauses this long after its tile was last drawn.
const ACTIVE_FOR: Duration = Duration::from_secs(2);
/// Frames per job, in flight or waiting to be reused.
const POOL: usize = 8;
/// TFR columns per frame.
const MAX_BATCH: usize = 128;
/// Most source data one job reads per wake-up, in seconds: bounds the
/// time a backfill takes per tick (≈ 5 ms for 22 kHz).
const MAX_STEP_S: f64 = 10.0;
/// Most spectra one TFR column averages (1 s at the shortest step).
const MAX_AVERAGE: usize = 100;

/// What a tile wants computed.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub kind: Kind,
    /// Raw or filtered history.
    pub plane: Plane,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Welch PSD of several channels.
    Psd {
        channels: Vec<usize>,
        /// Segment length (rounded to a power of two in samples).
        segment_s: f64,
        /// Time constant of the exponential average.
        average_s: f64,
        /// Highest frequency sent to the UI.
        f_max: f64,
    },
    /// STFT spectrogram of one channel.
    Tfr {
        channel: usize,
        f_max: f64,
        window_s: f64,
        hop_s: f64,
        /// Moving average of the power over this much time (0: off).
        average_s: f64,
    },
}

/// The numbers a job's results follow, known when it is submitted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    /// FFT length, in (decimated) samples.
    pub n: usize,
    /// Samples between two segments or columns, in (decimated) samples.
    pub hop: usize,
    /// Downsampling factor before the FFT (TFR; 1 for PSD).
    pub factor: usize,
    /// Rate the FFT sees.
    pub rate: f64,
    /// Bins sent per channel or column: frequencies `k · df` for
    /// `k < bins`.
    pub bins: usize,
    pub df: f64,
}

impl Plan {
    /// `None` for an irregular stream (rate 0) or nothing to show.
    pub fn new(kind: &Kind, rate: f64) -> Option<Plan> {
        // NaN (unknown) or 0 (irregular): no spectra.
        if rate.is_nan() || rate <= 0.0 {
            return None;
        }
        let (factor, n, hop_s, f_max) = match *kind {
            Kind::Psd {
                segment_s, f_max, ..
            } => {
                let n = fft_len(segment_s, rate);
                (1, n, n as f64 / 2.0 / rate, f_max)
            }
            Kind::Tfr {
                f_max,
                window_s,
                hop_s,
                ..
            } => {
                // At least 4 samples per period of the highest frequency:
                // the anti-aliasing filter then has room to work.
                let factor = ((rate / (4.0 * f_max)).floor() as usize).max(1);
                let dec_rate = rate / factor as f64;
                (factor, fft_len(window_s, dec_rate), hop_s, f_max)
            }
        };
        let rate = rate / factor as f64;
        let df = rate / n as f64;
        let bins = ((f_max / df).floor() as usize + 1).min(n / 2 + 1);
        let hop = ((hop_s * rate).round() as usize).max(1);
        (bins >= 2).then_some(Plan {
            n,
            hop,
            factor,
            rate,
            bins,
            df,
        })
    }

    /// Seconds between two TFR columns (or PSD segments).
    pub fn hop_s(&self) -> f64 {
        self.hop as f64 / self.rate
    }
}

/// One batch of results.
///
/// - PSD: `values` holds the averaged density of every channel, one after
///   the other (`bins` each, in signal units² per Hz); `first` is the number
///   of segments averaged so far; `times` is empty.
/// - TFR: `values` holds `times.len()` columns (`bins` each, in dB);
///   `first` is the number of the first column, counted from the job's
///   start; `times[i]` is the time of column `first + i` (its centre, on
///   this machine's clock; NaN if unknown).
pub struct Frame {
    /// Increases when a TFR job starts over (after a re-filter): older
    /// columns are stale.
    pub epoch: u32,
    pub first: u64,
    pub values: Vec<f32>,
    pub times: Vec<f64>,
}

/// The UI side of a job. Dropping it ends the job.
pub struct Handle {
    pub plan: Plan,
    frames: Receiver<Frame>,
    recycle: SyncSender<Frame>,
    /// Bumped by [`Handle::touch`]; the job computes while it changes.
    /// The worker also sees the handle is gone when it holds the last
    /// reference (`Arc::strong_count`).
    seen: Arc<AtomicU64>,
}

impl Handle {
    /// "The tile was drawn": keeps the job computing.
    pub fn touch(&self) {
        // Relaxed: only "has it changed" matters, not ordering with other
        // memory.
        self.seen.fetch_add(1, Ordering::Relaxed);
    }

    /// Hands every waiting frame to `f`, oldest first, and returns them to
    /// the pool. Never waits.
    pub fn drain(&self, mut f: impl FnMut(&Frame)) {
        while let Ok(frame) = self.frames.try_recv() {
            f(&frame);
            // Room is guaranteed: the pool holds `POOL` frames in all.
            let _ = self.recycle.try_send(frame);
        }
    }
}

/// The spectral thread. Dropping it stops the thread.
pub struct Spectral {
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Spectral {
    pub fn start() -> std::io::Result<Spectral> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("spectral".into())
            .spawn(move || {
                // Spectra are background work: they give way to ingest and
                // to the recorder (AGENTS.md, "Light footprint").
                crate::telemetry::background_thread();
                run(rx)
            })?;
        Ok(Spectral {
            jobs: Some(tx),
            thread: Some(thread),
        })
    }

    /// Starts computing `request` on `store`'s history. `None` if the
    /// stream has no regular rate, a channel doesn't exist or the thread
    /// has stopped.
    pub fn submit(
        &self,
        request: &Request,
        store: &PlanesReader,
        time: &TimeMap,
        stats: &Arc<Stats>,
    ) -> Option<Handle> {
        let (job, handle) = Job::new(request, store, time, stats)?;
        self.jobs.as_ref()?.send(job).ok()?;
        Some(handle)
    }
}

impl Drop for Spectral {
    fn drop(&mut self) {
        // Closing the channel ends the thread's wait; it finishes its
        // current tick (a few ms at most) and returns.
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(jobs_rx: Receiver<Job>) {
    let mut jobs: Vec<Job> = Vec::new();
    let mut next = Instant::now();
    loop {
        // Wait for the next tick, or a new job (computed at once).
        let wait = if jobs.is_empty() {
            match jobs_rx.recv() {
                Ok(job) => Ok(job),
                Err(_) => return,
            }
        } else {
            jobs_rx.recv_timeout(next.saturating_duration_since(Instant::now()))
        };
        match wait {
            Ok(job) => {
                jobs.push(job);
                next = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = Instant::now();
        if now < next {
            continue;
        }
        // A job whose handle is gone: the worker holds the only reference.
        jobs.retain(|j| Arc::strong_count(&j.seen) > 1);
        let mut any_active = false;
        for job in &mut jobs {
            if job.active(now) {
                any_active = true;
                job.step();
            }
        }
        // A deadline, not a sleep: the tick's own work doesn't stretch the
        // period (AGENTS.md: don't rely on sleep precision).
        next += if any_active { TICK } else { IDLE_TICK };
        next = next.max(now);
    }
}

/// The worker side of a job.
struct Job {
    plan: Plan,
    store: Reader,
    time: TimeMap,
    stats: Arc<Stats>,
    seen: Arc<AtomicU64>,
    seen_last: u64,
    active_until: Option<Instant>,
    frames: SyncSender<Frame>,
    pool: Receiver<Frame>,
    /// Rewrites of the history seen so far, and whether one waits to be
    /// taken over (once re-filtering has finished).
    generation: u64,
    restart: bool,
    state: State,
}

// Variant sizes differ (a few hundred bytes); one per job, so boxing would
// only add an indirection.
#[allow(clippy::large_enum_variant)]
enum State {
    Psd(Psd),
    Tfr(Tfr),
}

struct Psd {
    channels: Vec<usize>,
    welch: Welch,
    segment: Vec<f32>,
    /// First sample of the next segment.
    next: Option<u64>,
    /// Samples of backlog worth reading: older ones would barely count in
    /// the average.
    keep: u64,
}

struct Tfr {
    channel: usize,
    decimator: Decimator,
    periodogram: Periodogram,
    /// The last `n` decimated samples, as a ring; `pos` is the oldest.
    window: Vec<f32>,
    pos: usize,
    filled: usize,
    /// Decimated samples since the last column.
    since: usize,
    /// First source sample the decimator saw, and decimated samples so
    /// far: decimated sample `j` is source sample `start + j · factor`.
    start: u64,
    decimated: u64,
    /// Next source sample to read; `None`: begin at the oldest.
    next: Option<u64>,
    source: Vec<f32>,
    linear: Vec<f32>,
    power: Vec<f32>,
    /// Number of the next column.
    column: u64,
    epoch: u32,
    /// The frame being filled.
    current: Option<Frame>,
    /// Optional averaging: the last `k` spectra (`k` rows of `bins` linear
    /// power values; empty when `k` is 1), the row written next, and how
    /// many rows hold a spectrum.
    k: usize,
    rows: Vec<f32>,
    row: usize,
    rows_filled: usize,
}

impl Job {
    fn new(
        request: &Request,
        store: &PlanesReader,
        time: &TimeMap,
        stats: &Arc<Stats>,
    ) -> Option<(Job, Handle)> {
        let rate = time.rate();
        let plan = Plan::new(&request.kind, rate)?;
        let reader = store.plane(request.plane).clone();
        let n_ch = reader.channels();
        let (state, frame_values, frame_times) = match &request.kind {
            Kind::Psd {
                channels,
                average_s,
                ..
            } => {
                if channels.is_empty() || channels.iter().any(|&c| c >= n_ch) {
                    return None;
                }
                let welch = Welch::new(plan.n, rate, channels.len(), plan.hop_s(), *average_s)?;
                let psd = Psd {
                    channels: channels.clone(),
                    welch,
                    segment: vec![0.0; plan.n],
                    next: None,
                    keep: plan.n as u64 + (average_s * 2.0 * rate) as u64,
                };
                (State::Psd(psd), channels.len() * plan.bins, 0)
            }
            Kind::Tfr {
                channel,
                f_max,
                average_s,
                ..
            } => {
                if *channel >= n_ch {
                    return None;
                }
                // Pass up to a little above the highest frequency shown,
                // and stay well below the new Nyquist frequency.
                let cutoff = (1.2 * f_max).min(0.4 * plan.rate);
                let decimator = Decimator::new(rate, plan.factor, cutoff).ok()?;
                // Columns averaged: the averaging time in steps (1 = off).
                let k = ((average_s / plan.hop_s()).round().max(1.0) as usize).min(MAX_AVERAGE);
                // Source block: at most half a frame of columns from one block.
                let block = (MAX_BATCH / 2 * plan.hop * plan.factor).clamp(256, 16_384);
                let tfr = Tfr {
                    channel: *channel,
                    decimator,
                    periodogram: Periodogram::new(plan.n, plan.rate)?,
                    window: vec![0.0; plan.n],
                    pos: 0,
                    filled: 0,
                    since: plan.hop,
                    start: 0,
                    decimated: 0,
                    next: None,
                    source: vec![0.0; block],
                    linear: vec![0.0; plan.n],
                    power: vec![0.0; plan.n / 2 + 1],
                    column: 0,
                    epoch: 0,
                    current: None,
                    k,
                    rows: vec![0.0; if k > 1 { k * plan.bins } else { 0 }],
                    row: 0,
                    rows_filled: 0,
                };
                (State::Tfr(tfr), MAX_BATCH * plan.bins, MAX_BATCH)
            }
        };
        let (frames_tx, frames_rx) = mpsc::sync_channel(POOL);
        let (pool_tx, pool_rx) = mpsc::sync_channel(POOL);
        for _ in 0..POOL {
            let frame = Frame {
                epoch: 0,
                first: 0,
                values: Vec::with_capacity(frame_values),
                times: Vec::with_capacity(frame_times),
            };
            let _ = pool_tx.try_send(frame);
        }
        let seen = Arc::new(AtomicU64::new(1));
        let job = Job {
            plan,
            generation: reader.rewrites().generation,
            store: reader,
            time: time.clone(),
            stats: Arc::clone(stats),
            seen: Arc::clone(&seen),
            seen_last: 0,
            active_until: None,
            frames: frames_tx,
            pool: pool_rx,
            restart: false,
            state,
        };
        let handle = Handle {
            plan,
            frames: frames_rx,
            recycle: pool_tx,
            seen,
        };
        Some((job, handle))
    }

    /// Whether the tile was drawn recently.
    fn active(&mut self, now: Instant) -> bool {
        let seen = self.seen.load(Ordering::Relaxed);
        if seen != self.seen_last {
            self.seen_last = seen;
            self.active_until = Some(now + ACTIVE_FOR);
        }
        self.active_until.is_some_and(|t| now < t)
    }

    /// Computes what new data allows and sends the results.
    ///
    /// **Hot path:** no allocation.
    fn step(&mut self) {
        // A filter change rewrites the history: start over once it is
        // done, so the result doesn't mix old and new filters for long.
        let generation = self.store.rewrites().generation;
        if generation != self.generation {
            self.generation = generation;
            self.restart = true;
        }
        if self.restart && !self.stats.refiltering.load(Ordering::Relaxed) {
            self.restart = false;
            match &mut self.state {
                State::Psd(p) => {
                    p.welch.reset();
                    p.next = None;
                }
                State::Tfr(t) => {
                    t.epoch += 1;
                    t.column = 0;
                    t.next = None;
                    if let Some(f) = t.current.as_mut() {
                        f.values.clear();
                        f.times.clear();
                        f.epoch = t.epoch;
                    }
                }
            }
        }
        match &mut self.state {
            State::Psd(p) => {
                if p.step(&self.store, &self.plan) {
                    // Skip this update if the UI hasn't returned a frame.
                    if let Ok(mut frame) = self.pool.try_recv() {
                        frame.first = p.welch.segments();
                        frame.values.clear();
                        for i in 0..p.channels.len() {
                            frame
                                .values
                                .extend_from_slice(&p.welch.density(i)[..self.plan.bins]);
                        }
                        let _ = self.frames.try_send(frame);
                    }
                }
            }
            State::Tfr(t) => {
                t.step(
                    &self.store,
                    &self.time,
                    &self.plan,
                    &self.pool,
                    &self.frames,
                );
                if let Some(frame) = t.current.take_if(|f| !f.times.is_empty()) {
                    let _ = self.frames.try_send(frame);
                }
            }
        }
    }
}

impl Psd {
    /// Adds every complete new segment. Returns whether there was one.
    fn step(&mut self, store: &Reader, plan: &Plan) -> bool {
        let n = plan.n as u64;
        let written = store.written();
        let oldest = store.readable().start;
        // A new job starts with the recent history, so the first result is
        // already an average.
        let mut next = self
            .next
            .unwrap_or(0)
            .max(written.saturating_sub(self.keep))
            .max(oldest);
        let mut any = false;
        while next + n <= written {
            let mut ok = true;
            for (i, &ch) in self.channels.iter().enumerate() {
                ok &= store.read(ch, next, &mut self.segment);
                if !ok {
                    break; // overwritten while reading: skip ahead
                }
                self.welch.add(i, &self.segment);
            }
            if !ok {
                next = store.readable().start.max(next + n);
                continue;
            }
            self.welch.end_segment();
            next += plan.hop as u64;
            any = true;
        }
        self.next = Some(next);
        any
    }
}

impl Tfr {
    /// Reads new source data and turns it into columns, until the data,
    /// the step budget or the free frames run out.
    fn step(
        &mut self,
        store: &Reader,
        time: &TimeMap,
        plan: &Plan,
        pool: &Receiver<Frame>,
        frames: &SyncSender<Frame>,
    ) {
        let written = store.written();
        let oldest = store.readable().start;
        let mut next = match self.next {
            Some(n) if n >= oldest => n,
            // First call, or lapped by the writer: begin at the oldest
            // sample (plus 0.1 s, so it isn't overwritten at once).
            _ => {
                let begin = (oldest + (0.1 * plan.rate) as u64 * plan.factor as u64).min(written);
                self.decimator.reset();
                self.filled = 0;
                self.since = plan.hop;
                self.start = begin;
                self.decimated = 0;
                self.row = 0;
                self.rows_filled = 0;
                begin
            }
        };
        let budget = (MAX_STEP_S * plan.rate) as u64 * plan.factor as u64;
        let end = written.min(next + budget);
        let block = self.source.len() as u64;
        while next < end {
            // A frame with room for every column one block can make.
            let room = self
                .current
                .as_ref()
                .is_some_and(|f| f.times.len() < MAX_BATCH / 2);
            if !room {
                if let Some(full) = self.current.take() {
                    // Never full: there are only POOL frames in all.
                    let _ = frames.try_send(full);
                }
                match pool.try_recv() {
                    Ok(mut frame) => {
                        frame.values.clear();
                        frame.times.clear();
                        frame.epoch = self.epoch;
                        frame.first = self.column;
                        self.current = Some(frame);
                    }
                    // The UI hasn't caught up: go on next tick.
                    Err(_) => break,
                }
            }
            let len = (end - next).min(block) as usize;
            if !store.read(self.channel, next, &mut self.source[..len]) {
                // Lapped while reading: start over at the oldest data.
                self.next = None;
                return;
            }
            next += len as u64;
            let m = self.decimator.process(&mut self.source[..len]);
            for i in 0..m {
                let v = self.source[i];
                self.window[self.pos] = v;
                self.pos = (self.pos + 1) % plan.n;
                self.filled = (self.filled + 1).min(plan.n);
                self.decimated += 1;
                self.since += 1;
                if self.filled == plan.n && self.since >= plan.hop {
                    self.since = 0;
                    self.column(time, plan);
                }
            }
        }
        self.next = Some(next);
    }

    /// The spectrum of the current window, as the next column in dB.
    fn column(&mut self, time: &TimeMap, plan: &Plan) {
        // The ring in time order: from `pos` (the oldest) to the end, then
        // the start.
        let (newer, older) = self.window.split_at(self.pos);
        self.linear[..older.len()].copy_from_slice(older);
        self.linear[older.len()..].copy_from_slice(newer);
        self.periodogram.density(&self.linear, &mut self.power);
        // Averaging: the mean (of the linear power) over the last `k`
        // spectra, placed at the middle one's time. Rows fill in order
        // 0, 1, …, so before the ring is full the first `rows_filled` rows
        // are the valid ones.
        let mut lag = 0; // decimated samples the column's centre moves back
        if self.k > 1 {
            let bins = plan.bins;
            self.rows[self.row * bins..(self.row + 1) * bins].copy_from_slice(&self.power[..bins]);
            self.row = (self.row + 1) % self.k;
            self.rows_filled = (self.rows_filled + 1).min(self.k);
            let m = self.rows_filled;
            let mean = &mut self.power[..bins];
            mean.fill(0.0);
            for r in self.rows.chunks_exact(bins).take(m) {
                for (o, &v) in mean.iter_mut().zip(r) {
                    *o += v;
                }
            }
            let scale = 1.0 / m as f32;
            for o in mean.iter_mut() {
                *o *= scale;
            }
            lag = ((m - 1) * plan.hop / 2) as u64;
        }
        // Every averaged spectrum is a full window, `hop` apart, so the
        // middle one's centre is never before the first sample.
        let centre = self.start + (self.decimated - plan.n as u64 / 2 - lag) * plan.factor as u64;
        let t = time.time_at(centre).unwrap_or(f64::NAN);
        // Always room (see `step`); if not, the column is left out and the
        // numbering stays consecutive.
        let Some(frame) = self.current.as_mut().filter(|f| f.times.len() < MAX_BATCH) else {
            return;
        };
        frame.times.push(t);
        frame.values.extend(
            self.power[..plan.bins]
                .iter()
                .map(|&p| 10.0 * p.max(1e-30).log10()),
        );
        self.column += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lslviz_core::{Planes, TimeWriter};
    use lslviz_testutil::assert_no_alloc;
    use std::f64::consts::PI;

    /// A two-channel stream at `rate`: channel 0 a sine at `f0` (amplitude
    /// 1), channel 1 at `f1` (amplitude 2); `seconds` of it, in 0.1 s chunks.
    struct Fixture {
        planes: Planes,
        time: TimeWriter,
        written: u64,
        rate: f64,
        /// Amplitude of white noise added to channel 0, and its generator.
        noise: f32,
        seed: u64,
    }

    impl Fixture {
        fn new(rate: f64, history_s: f64) -> Fixture {
            let n = (history_s * rate) as usize;
            Fixture {
                planes: Planes::new(2, n, n),
                time: TimeWriter::new(rate),
                written: 0,
                rate,
                noise: 0.0,
                seed: 1,
            }
        }

        fn push(&mut self, seconds: f64, f0: f64, f1: f64) {
            let chunk = (self.rate / 10.0) as usize;
            let mut buf = vec![0.0f32; chunk * 2];
            for _ in 0..(seconds * 10.0).round() as usize {
                for (i, s) in buf.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let t = (self.written + i as u64) as f64 / self.rate;
                    // A small linear congruential generator: uniform in
                    // [-1, 1), reproducible.
                    self.seed = self
                        .seed
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    let u = (self.seed >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
                    s[0] = (2.0 * PI * f0 * t).sin() as f32 + self.noise * u;
                    s[1] = 2.0 * (2.0 * PI * f1 * t).sin() as f32;
                }
                self.planes.push(&buf, &buf);
                self.written += chunk as u64;
                self.time.add_chunk(
                    self.written - 1,
                    100.0 + (self.written - 1) as f64 / self.rate,
                );
            }
        }

        fn job(&self, kind: Kind) -> (Job, Handle) {
            let request = Request {
                kind,
                plane: Plane::Filtered,
            };
            Job::new(
                &request,
                &self.planes.reader(),
                &self.time.reader(),
                &Arc::new(Stats::new()),
            )
            .expect("valid request")
        }
    }

    fn peak(values: &[f32], df: f64) -> f64 {
        let k = values
            .iter()
            .enumerate()
            .skip(1)
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map_or(0, |(k, _)| k);
        k as f64 * df
    }

    #[test]
    fn plans_round_to_powers_of_two_and_downsample_the_tfr() {
        let psd = Kind::Psd {
            channels: vec![0],
            segment_s: 1.0,
            average_s: 2.0,
            f_max: 500.0,
        };
        let p = Plan::new(&psd, 22_000.0).expect("regular");
        assert_eq!((p.n, p.hop, p.factor), (16_384, 8_192, 1));
        assert_eq!(p.bins, (500.0 / p.df) as usize + 1);
        let tfr = Kind::Tfr {
            channel: 0,
            f_max: 200.0,
            window_s: 0.5,
            hop_s: 0.025,
            average_s: 0.0,
        };
        let p = Plan::new(&tfr, 22_000.0).expect("regular");
        assert_eq!(p.factor, 27); // 22 kHz → 815 Hz
        assert_eq!(p.n, 512);
        assert_eq!(p.hop, 20);
        assert!(p.bins * 2 < p.n);
        assert!(
            Plan::new(&tfr, 0.0).is_none(),
            "irregular streams have no spectra"
        );
    }

    #[test]
    fn psd_finds_each_channels_sine() {
        let mut fx = Fixture::new(1_000.0, 20.0);
        let (mut job, handle) = fx.job(Kind::Psd {
            channels: vec![1, 0],
            segment_s: 1.0,
            average_s: 2.0,
            f_max: 200.0,
        });
        fx.push(4.0, 10.0, 60.0);
        job.step();
        let plan = handle.plan;
        let mut got = None;
        handle.drain(|f| got = Some((f.first, f.values.clone())));
        let (segments, values) = got.expect("a frame");
        assert!(segments >= 2, "{segments} segments");
        let (ch1, ch0) = values.split_at(plan.bins);
        assert!((peak(ch1, plan.df) - 60.0).abs() <= plan.df);
        assert!((peak(ch0, plan.df) - 10.0).abs() <= plan.df);
        // Nothing new: no frame.
        job.step();
        handle.drain(|_| panic!("no new segment"));
        // New data: averaged in without allocating.
        fx.push(1.0, 10.0, 60.0);
        assert_no_alloc(|| job.step());
        let mut more = 0;
        handle.drain(|f| more = f.first);
        assert!(more > segments, "{more} segments");
    }

    #[test]
    fn tfr_fills_the_history_then_follows_and_does_not_allocate() {
        let rate = 22_000.0;
        let mut fx = Fixture::new(rate, 4.0);
        let (mut job, handle) = fx.job(Kind::Tfr {
            channel: 0,
            f_max: 200.0,
            window_s: 0.5,
            hop_s: 0.025,
            average_s: 0.0,
        });
        let plan = handle.plan;
        fx.push(3.0, 50.0, 1.0);
        let mut columns = Vec::new(); // (number, time, peak frequency)
        let collect = |handle: &Handle, columns: &mut Vec<(u64, f64, f64)>| {
            handle.drain(|f| {
                for (i, (t, col)) in f.times.iter().zip(f.values.chunks(plan.bins)).enumerate() {
                    columns.push((f.first + i as u64, *t, peak(col, plan.df)));
                }
            });
        };
        job.step();
        collect(&handle, &mut columns);
        // ≈ (3 s − 0.1 s start − 0.63 s window) / 25 ms ≈ 90 columns.
        assert!(
            (80..100).contains(&columns.len()),
            "{} columns",
            columns.len()
        );
        for (i, &(k, t, f)) in columns.iter().enumerate() {
            assert_eq!(k, i as u64, "consecutive");
            assert!((f - 50.0).abs() <= plan.df, "column {k}: peak at {f} Hz");
            if i > 0 {
                let dt = t - columns[i - 1].1;
                assert!((dt - plan.hop_s()).abs() < 1e-3, "column spacing {dt}");
            }
        }
        // The newest column is centred half a window before the newest
        // sample (stream time = 100 s + n / rate).
        let newest = 100.0 + (fx.written - 1) as f64 / rate;
        let half = plan.n as f64 / 2.0 / plan.rate;
        let lag = newest - columns.last().expect("columns").1;
        assert!(lag >= half && lag < half + plan.hop_s() + 0.01, "lag {lag}");

        // New data: only new columns, without allocating.
        fx.push(1.0, 50.0, 1.0);
        let before = columns.len();
        assert_no_alloc(|| job.step());
        collect(&handle, &mut columns);
        let new = columns.len() - before;
        assert!((38..=42).contains(&new), "{new} new columns for 1 s");
        assert_eq!(columns[before].0, before as u64);
    }

    #[test]
    fn tfr_averaging_smooths_noise_and_moves_columns_to_their_middle() {
        // Noise plus a 50 Hz sine at 1 kHz; the same data without and with
        // 1 s of averaging (40 spectra at 25 ms steps).
        let rate = 1_000.0;
        let run = |average_s: f64| {
            let mut fx = Fixture::new(rate, 10.0);
            fx.noise = 1.0;
            let kind = Kind::Tfr {
                channel: 0,
                f_max: 200.0,
                window_s: 0.5,
                hop_s: 0.025,
                average_s,
            };
            let (mut job, handle) = fx.job(kind);
            let plan = handle.plan;
            fx.push(6.0, 50.0, 1.0);
            job.step();
            let mut cols: Vec<(f64, Vec<f32>)> = Vec::new();
            handle.drain(|f| {
                for (t, c) in f.times.iter().zip(f.values.chunks(plan.bins)) {
                    cols.push((*t, c.to_vec()));
                }
            });
            // Following new data doesn't allocate, also when averaging.
            fx.push(0.5, 50.0, 1.0);
            assert_no_alloc(|| job.step());
            (plan, fx.written, cols)
        };
        let (plan, written, plain) = run(0.0);
        let (_, _, smooth) = run(1.0);
        assert_eq!(plain.len(), smooth.len(), "one column per step either way");

        // Spread (in dB) of the noise bins 100–200 Hz over the last 80
        // columns: averaging makes it much smaller.
        let spread = |cols: &[(f64, Vec<f32>)]| {
            let (k0, k1) = ((100.0 / plan.df) as usize, plan.bins);
            let mut v = Vec::new();
            for (_, c) in &cols[cols.len() - 80..] {
                v.extend_from_slice(&c[k0..k1]);
            }
            let mean = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
        };
        let (a, b) = (spread(&plain), spread(&smooth));
        assert!(b < 0.5 * a, "spread {a:.2} dB → {b:.2} dB");
        // The sine stays where it is.
        let last = &smooth.last().expect("columns").1;
        assert!((peak(last, plan.df) - 50.0).abs() <= plan.df);

        // Times: the same spacing; the averaged column sits at the middle
        // of its 40 spectra, (40 − 1) / 2 steps further back.
        let newest = 100.0 + (written - 1) as f64 / rate;
        let lag = |cols: &[(f64, Vec<f32>)]| newest - cols.last().expect("columns").0;
        let shift = lag(&smooth) - lag(&plain);
        let want = 39.0 / 2.0 * plan.hop_s();
        assert!((shift - want).abs() < 0.6 * plan.hop_s(), "shift {shift} s");
        assert!(smooth.windows(2).all(|w| w[1].0 > w[0].0));
    }

    #[test]
    fn a_lapped_tfr_starts_again_at_the_oldest_data() {
        let mut fx = Fixture::new(1_000.0, 2.0);
        let (mut job, handle) = fx.job(Kind::Tfr {
            channel: 1,
            f_max: 100.0,
            window_s: 0.25,
            hop_s: 0.05,
            average_s: 0.0,
        });
        fx.push(1.0, 1.0, 30.0);
        job.step();
        handle.drain(|_| {});
        // Paused while 5 s arrive (more than the 2 s history).
        fx.push(5.0, 1.0, 30.0);
        job.step();
        let mut times = Vec::new();
        handle.drain(|f| times.extend_from_slice(&f.times));
        let oldest = 100.0 + (fx.written - 2_000) as f64 / 1_000.0;
        assert!(times[0] > oldest, "starts inside the history");
        assert!(times.windows(2).all(|w| w[1] > w[0]));
    }
}

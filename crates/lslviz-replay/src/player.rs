//! The player thread: opens an XDF file and republishes its streams as LSL
//! outlets, paced against the clock.
//!
//! The thread owns everything (file, outlets, clock). The UI talks to it
//! through three channels that never block the UI:
//! - [`Command`]s over an `mpsc` channel (`send` never waits);
//! - [`Event`]s back (the file's description once it is indexed), which
//!   the UI polls with `try_recv`;
//! - a [`Status`] of atomics (position, state, consumers) that the UI reads
//!   every frame. Python analogy: a `queue.Queue` each way plus a few
//!   shared numbers, except that the numbers can't tear.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lslviz_lsl::{ChannelFormat, Lsl, LslError, Outlet, StreamInfo, Values};
use lslviz_xdf::{SampleData, XdfFile};

use crate::clock::PlayClock;
use crate::source::{self, Feeder, Segment, Timeline};
use crate::{SOURCE_PREFIX, with_source_id};

/// Feeding interval while playing. Each wake-up sends what is due by the
/// clock, so a late wake-up (Windows' 15.6 ms timer) only makes the next
/// chunk larger; nothing drifts.
const TICK: Duration = Duration::from_millis(10);
/// How often the consumer count is refreshed while paused.
const IDLE_REFRESH: Duration = Duration::from_millis(500);
/// Speeds outside this range are clamped (UI.md: up to 16×).
pub const SPEED_RANGE: (f64, f64) = (0.05, 16.0);
/// Seek-bar ticks: at most this many marker events are read at open.
const MAX_MARKER_TICKS: usize = 10_000;
/// liblsl buffer of each outlet, in seconds.
const OUTLET_BUFFER_S: i32 = 10;

/// What the player should do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    /// Pause and go back to the start.
    Stop,
    /// Jump to a position (seconds from the start of the file).
    Seek(f64),
    Speed(f64),
    Loop(bool),
    /// Republish these streams (indices into [`FileInfo::streams`]);
    /// outlets of the others are closed.
    Select(Vec<usize>),
}

/// Sent once, when the file is indexed (or could not be).
#[derive(Clone, Debug)]
pub enum Event {
    Opened(FileInfo),
    Failed(String),
}

/// The file, as the UI shows it.
#[derive(Clone, Debug)]
pub struct FileInfo {
    pub path: PathBuf,
    /// File size in bytes.
    pub size: u64,
    /// Seconds from the first to the last sample of any stream.
    pub duration: f64,
    pub streams: Vec<StreamSummary>,
    /// `(position, label)` of the file's marker events (seek-bar ticks).
    pub markers: Vec<(f64, String)>,
    /// Source id of the playback-event stream, if published.
    pub events_source_id: Option<String>,
}

/// One stream of the file.
#[derive(Clone, Debug)]
pub struct StreamSummary {
    /// XDF stream id.
    pub id: u32,
    pub name: String,
    pub stream_type: String,
    pub channel_count: usize,
    /// 0 = irregular.
    pub nominal_srate: f64,
    /// `float32`, `string`, …
    pub format: &'static str,
    pub duration: f64,
    /// The source id it is republished under.
    pub source_id: String,
}

/// Playback state, as stored in [`Status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Indexing the file.
    Opening,
    Paused,
    Playing,
    /// Reached the end (without loop).
    Ended,
    /// The file could not be opened.
    Failed,
}

impl State {
    fn from_u8(v: u8) -> State {
        match v {
            1 => State::Paused,
            2 => State::Playing,
            3 => State::Ended,
            4 => State::Failed,
            _ => State::Opening,
        }
    }
}

/// Live numbers of the player, written by its thread and read by the UI.
///
/// Atomics instead of a `Mutex`: one writer, readers never wait. `Relaxed`
/// ordering is enough because each number is read on its own (no reader
/// needs two of them to be from the same moment).
#[derive(Debug, Default)]
pub struct Status {
    /// `f64` bits (there is no `AtomicF64`): `f64::to_bits` / `from_bits`.
    position: AtomicU64,
    speed: AtomicU64,
    state: AtomicU8,
    /// Outlets with at least one consumer, and outlets in total.
    consumers: AtomicU32,
    outlets: AtomicU32,
}

impl Status {
    /// Seconds from the start of the file.
    pub fn position(&self) -> f64 {
        f64::from_bits(self.position.load(Ordering::Relaxed))
    }

    pub fn speed(&self) -> f64 {
        f64::from_bits(self.speed.load(Ordering::Relaxed))
    }

    pub fn state(&self) -> State {
        State::from_u8(self.state.load(Ordering::Relaxed))
    }

    /// `(outlets with consumers, outlets)`.
    pub fn consumers(&self) -> (u32, u32) {
        (
            self.consumers.load(Ordering::Relaxed),
            self.outlets.load(Ordering::Relaxed),
        )
    }

    fn set_state(&self, s: State) {
        self.state.store(s as u8, Ordering::Relaxed);
    }
}

/// Playback settings at start.
#[derive(Clone, Debug)]
pub struct Options {
    pub speed: f64,
    pub looping: bool,
    /// Publish a marker stream of playback events (play, pause, seek, …).
    pub events: bool,
    /// Streams to republish (indices into the file's streams); `None`: all.
    pub selected: Option<Vec<usize>>,
    /// Start playing as soon as the file is open.
    pub autoplay: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            speed: 1.0,
            looping: false,
            events: true,
            selected: None,
            autoplay: false,
        }
    }
}

/// Handle to a player thread. Dropping it ends playback: the thread sees
/// the closed channel, closes its outlets and exits (without the UI
/// waiting for it).
pub struct Player {
    commands: Sender<Command>,
    events: Receiver<Event>,
    status: Arc<Status>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Starts a thread that opens `path` and publishes its streams.
    pub fn start(lsl: &Lsl, path: &Path, options: Options) -> std::io::Result<Player> {
        let (commands, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let status = Arc::new(Status::default());
        let (lsl, path, st) = (lsl.clone(), path.to_path_buf(), Arc::clone(&status));
        let thread = std::thread::Builder::new()
            .name("xdf-replay".into())
            .spawn(move || run(&lsl, &path, options, &rx, &tx, &st))?;
        Ok(Player {
            commands,
            events,
            status,
            thread: Some(thread),
        })
    }

    /// Sends a command (never blocks; ignored if the thread has ended).
    pub fn send(&self, c: Command) {
        let _ = self.commands.send(c);
    }

    /// The next event, if any (never blocks).
    pub fn poll_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Ends playback and waits for the thread (for command-line use; the
    /// UI just drops the player).
    pub fn join(mut self) {
        let thread = self.thread.take();
        drop(self); // closes the command channel
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}

/// A short, stable fingerprint of a file (FNV-1a over its path and size),
/// so a replayed stream keeps its source id across restarts.
pub fn file_hash(path: &Path, len: u64) -> String {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let text = path.to_string_lossy();
    for b in text.as_bytes().iter().chain(&len.to_le_bytes()) {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", (h ^ (h >> 32)) as u32)
}

/// The thread's state while the file is open.
struct Session<'a> {
    lsl: &'a Lsl,
    file: &'a XdfFile,
    timeline: &'a Timeline,
    info: &'a FileInfo,
    status: &'a Status,
    clock: PlayClock,
    looping: bool,
    /// One per selected stream: its index in the file, outlet and channels.
    outlets: Vec<(usize, Option<Outlet>, usize)>,
    feeder: Option<Feeder>,
    events: Option<Outlet>,
    /// Reused buffers.
    stamps: Vec<f64>,
    /// A push failed (logged once until one succeeds again).
    push_failed: bool,
}

fn run(
    lsl: &Lsl,
    path: &Path,
    options: Options,
    rx: &Receiver<Command>,
    tx: &Sender<Event>,
    status: &Status,
) {
    status
        .speed
        .store(options.speed.to_bits(), Ordering::Relaxed);
    let file = match XdfFile::open(path) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("cannot replay {}: {e}", path.display());
            status.set_state(State::Failed);
            let _ = tx.send(Event::Failed(e.to_string()));
            return;
        }
    };
    let timeline = Timeline::new(&file);
    let hash = file_hash(path, file.file_len);
    let markers = source::markers(&file, &timeline, MAX_MARKER_TICKS).unwrap_or_else(|e| {
        log::warn!("markers of {} not readable: {e}", path.display());
        Vec::new()
    });
    let info = FileInfo {
        path: path.to_path_buf(),
        size: file.file_len,
        duration: timeline.duration,
        streams: file
            .streams
            .iter()
            .enumerate()
            .map(|(i, s)| StreamSummary {
                id: s.id,
                name: s.info.name.clone(),
                stream_type: s.info.stream_type.clone(),
                channel_count: s.info.channel_count,
                nominal_srate: s.info.nominal_srate,
                format: s.info.format.as_str(),
                duration: timeline.stream_duration(&file, i),
                source_id: format!("{SOURCE_PREFIX}{hash}:{}", s.id),
            })
            .collect(),
        markers,
        events_source_id: options
            .events
            .then(|| format!("{SOURCE_PREFIX}{hash}:playback")),
    };
    let mut session = Session {
        lsl,
        file: &file,
        timeline: &timeline,
        info: &info,
        status,
        clock: PlayClock::new(),
        looping: options.looping,
        outlets: Vec::new(),
        feeder: None,
        events: None,
        stamps: Vec::new(),
        push_failed: false,
    };
    session
        .clock
        .set_speed(clamp_speed(options.speed), lsl.local_clock());
    if let Some(sid) = &info.events_source_id {
        session.events = events_outlet(lsl, sid)
            .inspect_err(|e| log::warn!("playback-event stream not published: {e}"))
            .ok();
    }
    let all: Vec<usize> = (0..file.streams.len()).collect();
    session.select(options.selected.as_deref().unwrap_or(&all));
    status.set_state(State::Paused);
    let _ = tx.send(Event::Opened(info.clone()));
    if options.autoplay {
        session.handle(Command::Play);
    }
    session.run(rx);
    log::info!("replay of {} ended", path.display());
}

impl Session<'_> {
    /// The command loop. Returns when the [`Player`] is dropped.
    fn run(&mut self, rx: &Receiver<Command>) {
        let mut next = Instant::now();
        let mut refresh = Instant::now();
        loop {
            // Block until the next tick (playing) or a command (paused).
            let wait = if self.clock.running() {
                next.saturating_duration_since(Instant::now())
            } else {
                IDLE_REFRESH
            };
            match rx.recv_timeout(wait) {
                Ok(c) => {
                    self.handle(c);
                    // Take every queued command before feeding.
                    loop {
                        match rx.try_recv() {
                            Ok(c) => self.handle(c),
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => return,
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            if self.clock.running() && now >= next {
                self.feed();
                next += TICK;
                if next < now {
                    next = now + TICK; // fell behind (a slow disk): no burst of ticks
                }
            }
            if now >= refresh {
                self.refresh_consumers();
                refresh = now + IDLE_REFRESH;
            }
        }
    }

    fn handle(&mut self, c: Command) {
        let now = self.lsl.local_clock();
        match c {
            Command::Play => {
                if self.status.state() == State::Ended {
                    self.seek(0.0, now);
                }
                self.clock.play(now);
                self.status.set_state(State::Playing);
                self.event("play", now);
            }
            Command::Pause => {
                if self.clock.running() {
                    self.clock.pause(now);
                    self.status.set_state(State::Paused);
                    self.event("pause", now);
                }
            }
            Command::Stop => {
                self.clock.pause(now);
                self.seek(0.0, now);
                self.status.set_state(State::Paused);
                self.event("stop", now);
            }
            Command::Seek(pos) => {
                self.seek(pos, now);
                if self.status.state() == State::Ended {
                    self.status.set_state(State::Paused);
                }
                self.event("seek", now);
            }
            Command::Speed(s) => {
                self.clock.set_speed(clamp_speed(s), now);
                self.status
                    .speed
                    .store(self.clock.speed().to_bits(), Ordering::Relaxed);
                self.event(&format!("speed {}x", self.clock.speed()), now);
            }
            Command::Loop(on) => self.looping = on,
            Command::Select(streams) => {
                self.select(&streams);
                let pos = self.clock.position(now);
                self.seek(pos, now);
            }
        }
    }

    /// Opens outlets for `streams` (keeping those already open) and closes
    /// the others; the feeder starts over at the current position.
    fn select(&mut self, streams: &[usize]) {
        let mut keep: Vec<(usize, Option<Outlet>, usize)> = Vec::new();
        for &i in streams {
            let Some(s) = self.file.streams.get(i) else {
                continue;
            };
            if let Some(k) = self.outlets.iter().position(|o| o.0 == i) {
                keep.push(self.outlets.swap_remove(k));
                continue;
            }
            let sid = &self.info.streams[i].source_id;
            let outlet = StreamInfo::from_xml(self.lsl, &with_source_id(&s.info.xml, sid))
                .and_then(|info| Outlet::new(&info, 0, OUTLET_BUFFER_S));
            match outlet {
                Ok(o) => keep.push((i, Some(o), s.info.channel_count)),
                Err(e) => {
                    log::warn!("stream {:?} not republished: {e}", s.info.name);
                    keep.push((i, None, s.info.channel_count));
                }
            }
        }
        self.outlets = keep; // dropping the rest closes their outlets
        let selected: Vec<usize> = self.outlets.iter().map(|o| o.0).collect();
        self.feeder = Feeder::new(self.file, self.timeline, &selected)
            .inspect_err(|e| log::warn!("cannot read samples: {e}"))
            .ok();
        self.status.outlets.store(
            self.outlets.iter().filter(|o| o.1.is_some()).count() as u32,
            Ordering::Relaxed,
        );
    }

    fn seek(&mut self, pos: f64, now: f64) {
        let pos = pos.clamp(0.0, self.timeline.duration);
        self.clock.seek(pos, now);
        if let Some(f) = &mut self.feeder
            && let Err(e) = f.seek(self.file, self.timeline, pos)
        {
            log::warn!("seek failed: {e}");
        }
        self.status.position.store(pos.to_bits(), Ordering::Relaxed);
    }

    /// Sends everything that is due now.
    fn feed(&mut self) {
        let Some(feeder) = &mut self.feeder else {
            return;
        };
        let now = self.lsl.local_clock();
        let due = self.clock.position(now);
        // The closure borrows the outlets, clock and buffers while the
        // feeder is borrowed by `feed`: disjoint fields, so Rust allows it.
        let (outlets, clock, stamps) = (&self.outlets, &mut self.clock, &mut self.stamps);
        let mut error = None;
        let result = feeder.feed(self.file, self.timeline, due, |seg| {
            if let (_, Some(outlet), cc) = &outlets[seg.slot]
                && let Err(e) = push(outlet, &seg, *cc, clock, stamps)
            {
                error = Some(e);
            }
        });
        if let Err(e) = result {
            log::warn!("reading samples failed, playback paused: {e}");
            self.clock.pause(now);
            self.status.set_state(State::Paused);
            return;
        }
        // Log changes only, not every failing tick.
        let failed = error.is_some();
        match (error, self.push_failed) {
            (Some(e), false) => log::warn!("republishing failed: {e}"),
            (None, true) => log::info!("republishing works again"),
            _ => {}
        }
        self.push_failed = failed;
        let finished = feeder.finished();
        self.status
            .position
            .store(due.min(self.timeline.duration).to_bits(), Ordering::Relaxed);
        if finished {
            if self.looping {
                self.seek(0.0, now);
                self.event("loop", now);
            } else {
                self.clock.pause(now);
                self.status.set_state(State::Ended);
                self.event("end", now);
            }
        }
    }

    fn refresh_consumers(&self) {
        let n = self
            .outlets
            .iter()
            .filter(|o| o.1.as_ref().is_some_and(Outlet::have_consumers))
            .count();
        self.status.consumers.store(n as u32, Ordering::Relaxed);
    }

    /// A playback event: `"<what> <position>"`, stamped on the republished
    /// time line so it lines up with the data.
    fn event(&mut self, what: &str, now: f64) {
        let pos = self.clock.position(now);
        let t = self.clock.stamp(pos);
        if let Some(o) = &self.events
            && let Err(e) = o.push_strings_stamped(&[&format!("{what} {pos:.3} s")], &[t])
        {
            log::warn!("playback event not sent: {e}");
        }
    }
}

fn clamp_speed(s: f64) -> f64 {
    if s.is_finite() {
        s.clamp(SPEED_RANGE.0, SPEED_RANGE.1)
    } else {
        1.0
    }
}

fn events_outlet(lsl: &Lsl, source_id: &str) -> Result<Outlet, LslError> {
    let info = StreamInfo::new(
        lsl,
        "dp-lslviz playback",
        "Markers",
        1,
        0.0,
        ChannelFormat::String,
        source_id,
    )?;
    Outlet::new(&info, 0, OUTLET_BUFFER_S)
}

/// Pushes one segment in the stream's own value type.
fn push(
    outlet: &Outlet,
    seg: &Segment<'_>,
    cc: usize,
    clock: &mut PlayClock,
    stamps: &mut Vec<f64>,
) -> Result<(), LslError> {
    stamps.clear();
    stamps.extend(seg.positions.iter().map(|&p| clock.stamp(p)));
    let r = seg.samples.start * cc..seg.samples.end * cc;
    let values = match &seg.block.data {
        SampleData::Float32(v) => Values::F32(&v[r]),
        SampleData::Double64(v) => Values::F64(&v[r]),
        SampleData::Int8(v) => Values::I8(&v[r]),
        SampleData::Int16(v) => Values::I16(&v[r]),
        SampleData::Int32(v) => Values::I32(&v[r]),
        SampleData::Int64(v) => Values::I64(&v[r]),
        SampleData::Strings { .. } => {
            // Marker streams: a few events per second, allocating is fine.
            let texts: Vec<&str> = seg
                .samples
                .clone()
                .flat_map(|k| (0..cc).map(move |ch| seg.block.string(k, ch).unwrap_or("")))
                .collect();
            return outlet.push_strings_stamped(&texts, stamps);
        }
    };
    outlet.push_chunk_stamped(values, stamps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_hash_is_short_and_depends_on_path_and_size() {
        let a = file_hash(Path::new("/no/such/file.xdf"), 10);
        assert_eq!(a.len(), 8);
        assert_eq!(a, file_hash(Path::new("/no/such/file.xdf"), 10));
        assert_ne!(a, file_hash(Path::new("/no/such/file.xdf"), 11));
        assert_ne!(a, file_hash(Path::new("/no/such/other.xdf"), 10));
    }

    #[test]
    fn speeds_are_clamped() {
        assert_eq!(clamp_speed(100.0), 16.0);
        assert_eq!(clamp_speed(0.0), 0.05);
        assert_eq!(clamp_speed(f64::NAN), 1.0);
    }
}

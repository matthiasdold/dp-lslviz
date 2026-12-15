//! The window: the UI shell of docs-level spec "UI.md" (tab bar, quick bar,
//! drop-down panels, a column grid of time-series tiles, status bar).
//!
//! What already works: several streams at once, each in one or more tiles;
//! linked time axis (one window, freeze and pan for all tiles); scroll and
//! sweep; channel visibility per stream; linked channel selection; colour
//! modes; light/dark mode following the OS; moving and resizing tiles.
//! What is visible but disabled until its milestone: filters (M9), PSD and
//! TFR tiles (M10), XDF playback (M8), markers (M7), workspace files.
//!
//! # Modules
//! - [`theme`]: colour tokens (dark/light pairs).
//! - [`colour`]: channel colour modes and palettes.
//! - [`layout`]: the column grid (pure geometry, tested).
//! - [`streams`]: one slot per shown stream (subscription, labels, hidden
//!   channels).
//! - [`timeseries`]: drawing one time-series tile.
//! - [`chrome`]: tab bar, quick bar, status bar, drop-down panels, dialogs.
//!
//! # How egui works (Python analogy)
//! egui is an *immediate-mode* GUI: there are no widget objects to keep and
//! update. Every frame, `App::ui` runs from top to bottom and describes the
//! whole window again (`if ui.button("Freeze").clicked() { ... }`). The
//! app's state lives in plain fields of `App`. Think of a function that
//! re-renders a page from a state dict, as in Streamlit, but 60 times per
//! second and in microseconds.
//!
//! # Footprint (AGENTS.md)
//! - The UI thread never calls liblsl, reads files or waits on other
//!   threads: discovery, ingest and telemetry run on their own threads.
//! - Frames are only drawn when something changes: with live, unfrozen data
//!   at most `fps_cap` per second; otherwise once per second (status bar)
//!   or on input. Minimized: nothing. Playback tab: no traces at all.

mod chrome;
mod colour;
mod file_dialog;
mod files;
mod follow;
mod layout;
mod playback;
mod settings;
mod spectra;
mod streams;
mod theme;
mod timeseries;
mod workspace;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, CursorIcon, Key, Modifiers, Order, Rect, Sense, Stroke, Ui, vec2,
};
use eframe::egui_wgpu::{self, WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu::{self, PowerPreference};
use lslviz_core::Plane;
use lslviz_lsl::Lsl;
use lslviz_render::TraceRenderer;

use crate::discovery::{Discovery, Found};
use crate::ingest::Subscription;
use crate::markers::MarkerSubscription;
use crate::spectral::Spectral;
use crate::telemetry::Sampler;
use colour::{Colormap, ColourMode};
use layout::{Grid, Place, TileId, drop_target};
use playback::PlaybackUi;
use spectra::{PsdTile, TfrTile};
use streams::{MarkerSlot, Slot, StreamId};
use theme::{ACCENT, CANVAS, MARKERS, ThemeChoice};
use timeseries::{Action, DrawCtx, MarkerView, PsdTarget, TimeSeriesTile};

/// A tile of the canvas, of one of the three kinds (UI.md §3.3).
///
/// An `enum` whose variants carry data: like a Python `Union` of three
/// classes, but `match` makes us handle every kind wherever the kind
/// matters.
// The variants differ in size (a few hundred bytes); with a handful of
// tiles, boxing the big one would only add an indirection.
#[allow(clippy::large_enum_variant)]
pub enum Tile {
    Series(TimeSeriesTile),
    Psd(PsdTile),
    Tfr(TfrTile),
}

impl Tile {
    pub fn stream(&self) -> StreamId {
        match self {
            Tile::Series(t) => t.stream,
            Tile::Psd(t) => t.stream,
            Tile::Tfr(t) => t.stream,
        }
    }

    /// The plane the tile reads.
    pub fn input(&self) -> Plane {
        match self {
            Tile::Series(t) => t.input,
            Tile::Psd(t) => t.input,
            Tile::Tfr(t) => t.input,
        }
    }

    pub fn is_spectral(&self) -> bool {
        !matches!(self, Tile::Series(_))
    }

    fn ui(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        rect: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
    ) -> Vec<Action> {
        match self {
            Tile::Series(t) => t.ui(ui, id, rect, slot, cx),
            Tile::Psd(t) => t.ui(ui, id, rect, slot, cx),
            Tile::Tfr(t) => t.ui(ui, id, rect, slot, cx),
        }
    }
}

/// What kind of tile to add, with its channels.
#[derive(Clone, Debug, PartialEq)]
enum NewTile {
    Series,
    Psd(Vec<usize>, Plane),
    Tfr(usize, Plane),
}

/// Seconds of (filtered) history kept per stream: the longest window.
/// The raw history is `--raw-history`, at most this.
pub const HISTORY_S: f64 = 20.0;
/// Window presets in the quick bar; Ctrl + wheel goes in between.
const WINDOWS_S: [f64; 6] = [0.5, 1.0, 2.0, 5.0, 10.0, 20.0];
const MIN_WINDOW_S: f64 = 0.1;
/// Space between tiles, in points.
const GAP: f32 = 10.0;
/// Samples per pixel of the window (1: no MSAA; traces are pixel columns
/// anyway).
const MSAA_SAMPLES: u32 = 1;
/// How often discovery looks again while something is missing.
const LOOKUP_EVERY: Duration = Duration::from_secs(3);

/// The Dareplane logo as the window icon (title bar, taskbar, Alt+Tab).
/// Stored as raw 128×128 RGBA pixels (`assets/icon-128.rgba`, made from
/// `packaging/icons/dp-lslviz-1024.png`), so no image decoder is needed.
/// macOS takes the icon from the app bundle instead.
fn window_icon() -> egui::IconData {
    const SIZE: u32 = 128;
    const RGBA: &[u8] = include_bytes!("../../assets/icon-128.rgba");
    // Checked at compile time: a wrong file size fails the build.
    const _: () = assert!(RGBA.len() == (SIZE * SIZE * 4) as usize);
    egui::IconData {
        rgba: RGBA.to_vec(),
        width: SIZE,
        height: SIZE,
    }
}

/// Opens the window and runs until it is closed. A missing liblsl is shown
/// inside the window instead of failing (AGENTS.md). `raw_history_s`:
/// seconds of raw history per stream (0 = no raw plane).
pub fn run(
    lsl: Result<Lsl, String>,
    raw_history_s: f64,
    workspace: Option<std::path::PathBuf>,
) -> anyhow::Result<()> {
    // Read before the window opens (the UI thread does no file I/O).
    let startup = workspace::Startup::read(workspace);
    // The integrated, low-power GPU by default (AGENTS.md); egui's default
    // is the high-performance one. `WGPU_POWER_PREF=high` opts in.
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.power_preference = PowerPreference::from_env().unwrap_or(PowerPreference::LowPower);
    let high_perf = setup.power_preference == PowerPreference::HighPerformance;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("dp-lslviz")
            // Wayland matches windows to their .desktop file by this id.
            .with_app_id("dp-lslviz")
            .with_icon(window_icon())
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([720.0, 420.0]),
        renderer: eframe::Renderer::Wgpu,
        // No MSAA and no depth buffer (the defaults, stated because the
        // trace pipeline must match egui's render pass).
        multisampling: MSAA_SAMPLES as u16,
        depth_buffer: 0,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: WgpuSetup::CreateNew(setup),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "dp-lslviz",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App::new(
                cc,
                lsl,
                high_perf,
                raw_history_s,
                startup,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("cannot open the window: {e}"))
}

/// The shared time axis of all time-series tiles (decision U3: always
/// linked).
pub struct TimeAxis {
    /// Visible span in seconds.
    pub window_s: f64,
    /// Sweep (wrap around, like an oscilloscope) instead of scroll.
    pub sweep: bool,
    /// Frozen: the view stands still while ingest continues.
    pub frozen: bool,
    /// While frozen: seconds panned back from the moment of freezing.
    pub pan_s: f64,
    /// The time at the right edge of every tile this frame, on this
    /// machine's clock: the newest sample of any stream when live, the
    /// freeze time minus the pan when frozen. `None` before any data.
    pub end_t: Option<f64>,
    /// The time the view was frozen at.
    pub frozen_at: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Viz,
    Playback,
}

/// The drop-down panels of the quick bar. Only one is open at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Panel {
    Streams,
    Filters,
    Display,
}

/// A stream to put in a new tile: one already shown, or one from discovery
/// (by its unique id, since the list changes with every lookup).
#[derive(Clone, Debug, PartialEq)]
enum Pick {
    Slot(StreamId),
    Found(String),
}

/// The "Add tile" dialog.
struct AddTile {
    pick: Option<Pick>,
    place: PlaceChoice,
    kind: TileKind,
    /// PSD: the ticked channels; TFR: the first one.
    channels: Vec<usize>,
    input: Plane,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TileKind {
    Series,
    Psd,
    Tfr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaceChoice {
    RightOfSelected,
    BelowSelected,
    NewColumn,
}

/// The graphics adapter, for the status bar and the default frame cap.
struct Gpu {
    name: String,
    /// A CPU (software) adapter: llvmpipe, lavapipe, WARP.
    software: bool,
    high_perf: bool,
    /// The trace renderer (M6); `None` if the adapter can't run it, then
    /// tiles draw egui meshes.
    traces: Option<TraceRenderer>,
}

struct App {
    lsl: Result<Lsl, String>,
    /// Seconds of raw history per stream (0: none; `--raw-history`).
    raw_history_s: f64,
    discovery: Option<Discovery>,
    /// Streams from the last lookup that no slot uses.
    found: Vec<Found>,
    lookup_error: Option<String>,
    last_lookup: Option<Instant>,
    next_lookup: Option<Instant>,
    /// Add a tile for the first stream found (built-in default workspace).
    auto_add: bool,

    slots: Vec<Slot>,
    /// Marker streams: subscribed when found, drawn in every tile (U4).
    marker_slots: Vec<MarkerSlot>,
    /// Display panel: draw markers at all.
    show_markers: bool,
    next_stream: StreamId,
    tiles: BTreeMap<TileId, Tile>,
    next_tile: TileId,
    grid: Grid,
    /// The "selected tile": new tiles go next to it.
    focused: Option<TileId>,
    /// A tile being dragged by its header.
    moving: Option<TileId>,

    tab: Tab,
    panel: Option<Panel>,
    /// The quick-bar button of the open panel (the panel hangs below it).
    panel_anchor: Rect,
    /// Whose channels the Streams panel lists.
    panel_stream: Option<StreamId>,
    channel_filter: String,
    group_channels: bool,
    add_tile: Option<AddTile>,
    /// The placement chosen last time, preselected in the dialog.
    last_place: PlaceChoice,

    time: TimeAxis,
    mains_hz: u32,
    colour: ColourMode,
    colormap: Colormap,
    /// Linked selection: highlighted in every tile.
    selected: Option<(StreamId, usize)>,
    theme: ThemeChoice,
    fps_cap: f64,
    line_px: f32,
    axis_labels: bool,
    /// Draw traces with the GPU renderer (when available). Off: egui meshes,
    /// for comparison and as the fallback.
    gpu_traces: bool,

    gpu: Option<Gpu>,
    high_perf: bool,
    meter: Meter,
    sampler: Option<Sampler>,
    /// The Playback tab and its player (M8).
    playback: PlaybackUi,
    /// The workspace file and settings.yaml (UI.md §5).
    ws: workspace::WorkspaceFile,
    /// The spectral thread (M10): started with the first PSD or TFR tile.
    /// `Err`: it could not be started (reported in the tiles).
    spectral: Option<Result<Spectral, String>>,
    /// Smooth scrolling of the live view's right edge.
    follow: follow::Follow,
    /// Origin of the steady clock `follow` runs on.
    started: Instant,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        lsl: Result<Lsl, String>,
        high_perf: bool,
        raw_history_s: f64,
        startup: workspace::Startup,
    ) -> App {
        theme::install(&cc.egui_ctx);
        let theme: ThemeChoice = startup.settings.theme.into();
        theme.apply(&cc.egui_ctx);
        // Discovery wakes the window when its answer is ready, so the UI
        // doesn't have to poll. `egui::Context` is a cheap, thread-safe handle.
        let discovery = lsl.as_ref().ok().and_then(|lsl| {
            let ctx = cc.egui_ctx.clone();
            match Discovery::start(lsl.clone(), move || ctx.request_repaint()) {
                Ok(mut d) => {
                    d.refresh();
                    Some(d)
                }
                Err(e) => {
                    log::error!("{e:#}");
                    None
                }
            }
        });
        let mut app = App {
            lsl,
            raw_history_s,
            discovery,
            found: Vec::new(),
            lookup_error: None,
            last_lookup: None,
            next_lookup: None,
            auto_add: true,
            slots: Vec::new(),
            marker_slots: Vec::new(),
            show_markers: true,
            next_stream: 1,
            tiles: BTreeMap::new(),
            next_tile: 1,
            grid: Grid::default(),
            focused: None,
            moving: None,
            tab: Tab::Viz,
            panel: None,
            panel_anchor: Rect::NOTHING,
            panel_stream: None,
            channel_filter: String::new(),
            group_channels: false,
            add_tile: None,
            last_place: PlaceChoice::RightOfSelected,
            time: TimeAxis {
                window_s: 10.0,
                sweep: false,
                frozen: false,
                pan_s: 0.0,
                end_t: None,
                frozen_at: None,
            },
            mains_hz: 50,
            colour: ColourMode::Uniform,
            colormap: Colormap::Viridis,
            selected: None,
            theme,
            fps_cap: 60.0,
            line_px: 1.0,
            axis_labels: true,
            gpu_traces: true,
            gpu: None,
            high_perf,
            meter: Meter::new(),
            sampler: Sampler::start()
                .inspect_err(|e| log::warn!("no CPU/memory telemetry: {e}"))
                .ok(),
            playback: PlaybackUi::new(),
            ws: workspace::WorkspaceFile::new(
                startup.settings,
                startup.settings_path,
                startup.settings_error,
            ),
            spectral: None,
            follow: follow::Follow::default(),
            started: Instant::now(),
        };
        // The workspace to start with (`--workspace`, else the default).
        // A broken file is reported and left untouched: it doesn't become
        // the file that changes are saved to.
        match startup.workspace {
            Some((path, Ok(ws))) => app.adopt_workspace(path, ws),
            Some((path, Err(e))) => {
                let msg = format!("cannot open {}: {e}", path.display());
                log::error!("{msg}");
                app.ws.error = Some(msg);
            }
            None => {}
        }
        app
    }

    // ------------------------------------------------------------------
    // Streams
    // ------------------------------------------------------------------

    fn refresh(&mut self) {
        if let Some(d) = &mut self.discovery {
            d.refresh();
        }
    }

    /// Replaces the list of found streams; the old handles are freed on the
    /// discovery thread.
    fn set_found(&mut self, found: Vec<Found>) {
        let old = std::mem::replace(&mut self.found, found);
        if let Some(d) = &self.discovery {
            d.recycle(old);
        }
    }

    /// Takes the discovery answer, if there is one (never waits).
    fn poll_discovery(&mut self) {
        let Some(lookup) = self.discovery.as_mut().and_then(Discovery::poll) else {
            return;
        };
        self.last_lookup = Some(Instant::now());
        match lookup {
            Ok(found) => {
                self.lookup_error = None;
                // Reconnect slots that wait for their stream; list the rest.
                // Marker streams are subscribed right away.
                let mut rest = Vec::new();
                let mut known_markers = Vec::new();
                for f in found {
                    if !f.is_trace {
                        match self.marker_slots.iter().position(|m| m.matches(&f)) {
                            Some(i) if self.marker_slots[i].sub.is_none() => {
                                self.subscribe_markers(i, f);
                            }
                            Some(_) => known_markers.push(f),
                            None => {
                                self.marker_slots.push(MarkerSlot::new(f.meta.clone()));
                                self.subscribe_markers(self.marker_slots.len() - 1, f);
                            }
                        }
                        continue;
                    }
                    match self
                        .slots
                        .iter()
                        .position(|s| s.sub.is_none() && s.matches(&f))
                    {
                        Some(i) => self.subscribe(i, f),
                        None => rest.push(f),
                    }
                }
                // Streams that are already shown are listed via their slot.
                let (shown, rest): (Vec<Found>, Vec<Found>) = rest
                    .into_iter()
                    .partition(|f| self.slots.iter().any(|s| s.matches(f)));
                if let Some(d) = &self.discovery {
                    d.recycle(shown);
                    d.recycle(known_markers);
                }
                self.set_found(rest);
                // Republished XDF streams get a tile each (UI.md §4,
                // auto-add); existing tiles were reconnected above. But if a
                // tile that auto-add didn't make (from a workspace, or added
                // by hand) shows one of the file's streams, the layout is
                // made for this recording: nothing is added.
                let covered = self.playback.republished().any(|(name, ty)| {
                    self.slots.iter().any(|s| {
                        s.meta.name == name
                            && s.meta.stream_type == ty
                            && !self.playback.handled(&s.meta.source_id)
                            && self.tiles.values().any(|t| t.stream() == s.id)
                    })
                });
                if covered {
                    self.playback.skip_tiles();
                }
                let replayed: Vec<String> = self
                    .found
                    .iter()
                    .filter(|f| f.is_trace && self.playback.take_tile(&f.meta.source_id))
                    .map(|f| f.meta.uid.clone())
                    .collect();
                for uid in replayed {
                    self.add_tile(Pick::Found(uid), Place::NewColumn, NewTile::Series);
                }
                if self.auto_add && self.tiles.is_empty() {
                    // The busiest stream: the stress test's main stream.
                    let best = self
                        .found
                        .iter()
                        .filter(|f| f.is_trace)
                        .max_by(|a, b| load(a).total_cmp(&load(b)))
                        .map(|f| f.meta.uid.clone());
                    if let Some(uid) = best {
                        self.add_tile(Pick::Found(uid), Place::NewColumn, NewTile::Series);
                    }
                }
            }
            Err(e) => self.lookup_error = Some(e),
        }
        self.schedule_lookup();
    }

    /// Looks again in a few seconds while something is missing.
    fn schedule_lookup(&mut self) {
        let wanted = self.tiles.is_empty()
            || self.panel == Some(Panel::Streams)
            || self.slots.iter().any(|s| s.sub.is_none())
            || self.marker_slots.iter().any(|m| m.sub.is_none())
            || self.playback.awaiting();
        self.next_lookup = wanted.then(|| Instant::now() + LOOKUP_EVERY);
    }

    fn subscribe(&mut self, slot: usize, found: Found) {
        let Ok(lsl) = &self.lsl else { return };
        let raw_s = self.raw_history_s;
        let slot = &mut self.slots[slot];
        let filters = &slot.filters;
        match Subscription::start(
            lsl,
            found.info,
            found.meta.clone(),
            HISTORY_S,
            raw_s,
            filters,
        ) {
            Ok(s) => {
                slot.filters_pending = false;
                slot.adopt(found.meta);
                slot.sub = Some(s);
                slot.error = None;
            }
            Err(e) => slot.error = Some(format!("{e:#}")),
        }
    }

    /// The ingest thread ends only on errors: show it, wait for the stream.
    fn check_subscriptions(&mut self) {
        let mut ended = false;
        for slot in &mut self.slots {
            if slot.sub.as_ref().is_some_and(Subscription::is_finished)
                && let Some(sub) = slot.sub.take()
            {
                // The thread has ended, so `finish` doesn't wait.
                if let Err(e) = sub.finish() {
                    log::error!("{e:#}");
                    slot.error = Some(format!("{e:#}"));
                }
                ended = true;
            }
        }
        for m in &mut self.marker_slots {
            if m.sub.as_ref().is_some_and(MarkerSubscription::is_finished)
                && let Some(sub) = m.sub.take()
            {
                if let Err(e) = sub.finish() {
                    log::error!("{e:#}");
                    m.error = Some(format!("{e:#}"));
                }
                ended = true;
            }
        }
        if ended {
            self.schedule_lookup();
        }
    }

    fn subscribe_markers(&mut self, i: usize, found: Found) {
        let m = &mut self.marker_slots[i];
        // `found.info` moves to the marker thread, which frees it there.
        match MarkerSubscription::start(found.info, &found.meta) {
            Ok(s) => {
                m.meta = found.meta;
                m.sub = Some(s);
                m.error = None;
            }
            Err(e) => m.error = Some(format!("{e:#}")),
        }
    }

    fn slot(&self, id: StreamId) -> Option<&Slot> {
        self.slots.iter().find(|s| s.id == id)
    }

    fn slot_mut(&mut self, id: StreamId) -> Option<&mut Slot> {
        self.slots.iter_mut().find(|s| s.id == id)
    }

    // ------------------------------------------------------------------
    // Tiles
    // ------------------------------------------------------------------

    /// Adds a tile of `kind` for `pick` at `place`.
    fn add_tile(&mut self, pick: Pick, place: Place, kind: NewTile) {
        let stream = match pick {
            Pick::Slot(id) => id,
            Pick::Found(uid) => {
                let Some(i) = self.found.iter().position(|f| f.meta.uid == uid) else {
                    return;
                };
                let f = self.found.remove(i);
                let id = self.next_stream;
                self.next_stream += 1;
                self.slots.push(Slot::new(id, f.meta.clone()));
                self.subscribe(self.slots.len() - 1, f);
                id
            }
        };
        self.auto_add = false;
        let id = self.next_tile;
        self.next_tile += 1;
        let tile = match kind {
            NewTile::Series => Tile::Series(TimeSeriesTile::new(stream)),
            NewTile::Psd(channels, input) => Tile::Psd(PsdTile::new(stream, channels, input)),
            NewTile::Tfr(channel, input) => Tile::Tfr(TfrTile::new(stream, channel, input)),
        };
        self.tiles.insert(id, tile);
        self.grid.insert(id, place);
        self.focused = Some(id);
        self.schedule_lookup();
    }

    /// The tile "right of / below" refers to: the selected tile, or the
    /// last one if none is selected.
    fn reference_tile(&self) -> Option<TileId> {
        self.focused
            .filter(|f| self.grid.contains(*f))
            .or_else(|| self.grid.last())
    }

    /// Where "right of / below the selected tile" puts a new tile.
    fn place_for(&self, choice: PlaceChoice) -> Place {
        match (choice, self.reference_tile()) {
            (PlaceChoice::RightOfSelected, Some(t)) => Place::Right(t),
            (PlaceChoice::BelowSelected, Some(t)) => Place::Below(t),
            _ => Place::NewColumn,
        }
    }

    fn close_tile(&mut self, id: TileId) {
        self.auto_add = false;
        let Some(tile) = self.tiles.remove(&id) else {
            return;
        };
        self.grid.remove(id);
        if self.focused == Some(id) {
            self.focused = None;
        }
        // The last tile of a stream: drop its slot, which stops the ingest
        // thread and frees the history.
        let sid = tile.stream();
        if !self.tiles.values().any(|t| t.stream() == sid) {
            self.slots.retain(|s| s.id != sid);
            if self.selected.is_some_and(|(s, _)| s == sid) {
                self.selected = None;
            }
            if self.panel_stream == Some(sid) {
                self.panel_stream = None;
            }
            self.refresh(); // list the stream again under "found"
        }
    }

    // ------------------------------------------------------------------
    // Time axis
    // ------------------------------------------------------------------

    fn set_frozen(&mut self, frozen: bool) {
        self.time.frozen = frozen;
        self.time.pan_s = 0.0;
        self.time.frozen_at = if frozen { self.time.end_t } else { None };
    }

    /// The newest sample time of any stream (one sample period after the
    /// newest sample's timestamp, on this machine's clock).
    fn newest_time(&self) -> Option<f64> {
        self.slots
            .iter()
            .filter_map(|s| {
                let sub = s.sub.as_ref()?;
                let w = sub.store.written().checked_sub(1)?;
                Some(sub.time.time_at(w)? + 1.0 / s.meta.rate)
            })
            .reduce(f64::max)
    }

    /// Sets this frame's `time.end_t` (U3: one time axis for all tiles).
    fn update_end_time(&mut self) {
        // Tracked while frozen too, so unfreezing continues smoothly.
        let live = self
            .follow
            .update(self.started.elapsed().as_secs_f64(), self.newest_time());
        if self.time.frozen {
            // Frozen before any data arrived: freeze at the first data.
            if self.time.frozen_at.is_none() {
                self.time.frozen_at = self.newest_time();
            }
            self.time.end_t = self.time.frozen_at.map(|f| f - self.time.pan_s);
            return;
        }
        // Not simply the newest sample: data arrives in chunks, and the view
        // would jump with them (see `follow`).
        self.time.end_t = live;
    }

    /// Pans by `d` seconds (positive: back in time). Freezes first.
    fn pan(&mut self, d: f64) {
        if !self.time.frozen {
            self.set_frozen(true);
        }
        self.time.pan_s = (self.time.pan_s + d).clamp(0.0, self.max_pan());
    }

    /// How far back the frozen view can go before some tile runs out of
    /// history: of its stream, in the plane it shows (the raw history may
    /// be shorter than the filtered one).
    fn max_pan(&self) -> f64 {
        let Some(frozen_at) = self.time.frozen_at else {
            return 0.0;
        };
        self.tiles
            .values()
            .filter_map(|t| {
                let sub = self.slot(t.stream())?.sub.as_ref()?;
                let oldest = sub
                    .time
                    .time_at(sub.store.plane(t.input()).readable().start)?;
                Some(frozen_at - oldest - self.time.window_s)
            })
            .fold(HISTORY_S, f64::min)
            .max(0.0)
    }

    fn zoom(&mut self, factor: f64) {
        self.time.window_s = (self.time.window_s * factor).clamp(MIN_WINDOW_S, HISTORY_S);
    }

    // ------------------------------------------------------------------
    // Frame
    // ------------------------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        let (save_as, save, open) = ctx.input_mut(|i| {
            // Ctrl+Shift+S first: Ctrl+S would also match it.
            let save_as = i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
            (
                save_as,
                i.consume_key(Modifiers::COMMAND, Key::S),
                i.consume_key(Modifiers::COMMAND, Key::O),
            )
        });
        if save_as {
            self.ask_save_as(ctx);
        } else if save {
            self.save_workspace(ctx);
        }
        if open {
            self.ask_open(ctx);
        }
        let (viz, playback, theme, freeze, gain) = ctx.input_mut(|i| {
            let gain = if typing {
                0.0
            } else if i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals) {
                1.25
            } else if i.key_pressed(Key::Minus) {
                0.8
            } else {
                0.0
            };
            (
                i.consume_key(Modifiers::COMMAND, Key::Num1),
                i.consume_key(Modifiers::COMMAND, Key::Num2),
                i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::L),
                // Consumed before any widget sees it, so a focused button
                // isn't pressed by Space at the same time.
                !typing && i.consume_key(Modifiers::NONE, Key::Space),
                gain,
            )
        });
        if viz {
            self.tab = Tab::Viz;
        }
        if playback {
            self.tab = Tab::Playback;
        }
        if theme {
            self.toggle_theme(ctx);
        }
        if freeze && self.tab == Tab::Viz {
            self.set_frozen(!self.time.frozen);
        }
        if gain != 0.0
            && let Some(t) = self.tiles.values_mut().find_map(|t| match t {
                Tile::Series(s) if s.hovered => Some(s),
                _ => None,
            })
        {
            t.change_gain(gain);
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.theme = ThemeChoice::toggled(ctx.theme() == egui::Theme::Dark);
        self.theme.apply(ctx);
    }

    /// The Viz tab's canvas: tiles, splitters, drag and drop.
    fn canvas(&mut self, ui: &mut Ui) {
        if let Err(e) = &self.lsl {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.heading("liblsl could not be loaded");
                ui.label(e);
                ui.label("Put the official liblsl next to this program, or set LSLVIZ_LIBLSL, or pass --liblsl.");
            });
            return;
        }
        let area = ui.max_rect();
        if self.grid.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(area.height() / 3.0);
                ui.heading("No tiles");
                ui.label(
                    "The first stream that appears is added automatically. \
                     Start one, e.g. `cargo run --release -p synth-outlet`, \
                     or add a tile with + Tile or Streams.",
                );
                if let Some(e) = &self.lookup_error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
            });
            return;
        }
        let dark = ui.visuals().dark_mode;
        let rects = self.grid.rects(area, GAP);
        // Shown marker streams, one label row each (U4: every tile).
        let markers: Vec<MarkerView> = if self.show_markers {
            self.marker_slots
                .iter()
                .enumerate()
                .filter(|(_, m)| m.shown)
                .filter_map(|(i, m)| Some((i, m, m.sub.as_ref()?)))
                .enumerate()
                .map(|(row, (i, m, sub))| MarkerView {
                    log: &sub.log,
                    name: &m.meta.name,
                    colour: MARKERS[i % MARKERS.len()].get(dark),
                    row,
                })
                .collect()
        } else {
            Vec::new()
        };
        // The spectral thread starts with the first PSD or TFR tile and then
        // stays (it sleeps without jobs).
        if self.spectral.is_none() && self.tiles.values().any(Tile::is_spectral) {
            self.spectral = Some(Spectral::start().map_err(|e| {
                log::error!("cannot start the spectral thread: {e}");
                format!("cannot start the spectral thread: {e}")
            }));
        }
        // PSD tiles a channel can be added to (right-click menu).
        let psd_targets: Vec<PsdTarget> = self
            .tiles
            .iter()
            .filter_map(|(&id, t)| match t {
                Tile::Psd(p) => Some(PsdTarget {
                    id,
                    stream: p.stream,
                    channels: p.channels.clone(),
                }),
                _ => None,
            })
            .collect();
        let cx = DrawCtx {
            psd_targets: &psd_targets,
            spectral: self.spectral.as_ref().and_then(|s| s.as_ref().ok()),
            markers: &markers,
            time: &self.time,
            colour: self.colour,
            colormap: self.colormap,
            dark,
            selected: self.selected,
            line_px: self.line_px,
            axis_labels: self.axis_labels,
            moving: self.moving.is_some(),
            raw_history: self.raw_history_s > 0.0,
            renderer: self
                .gpu
                .as_ref()
                .and_then(|g| g.traces.as_ref())
                .filter(|_| self.gpu_traces),
        };
        let mut actions = Vec::new();
        for &(id, rect) in &rects {
            let Some(tile) = self.tiles.get_mut(&id) else {
                continue;
            };
            let Some(slot) = self.slots.iter().find(|s| s.id == tile.stream()) else {
                continue;
            };
            for a in tile.ui(ui, id, rect, slot, &cx) {
                actions.push((id, a));
            }
        }
        if let Some(f) = self.focused
            && let Some((_, r)) = rects.iter().find(|(id, _)| *id == f)
            && rects.len() > 1
        {
            ui.painter().rect_stroke(
                *r,
                6.0,
                Stroke::new(1.0, ACCENT.get(dark).gamma_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
        }

        // Borders between tiles: drag to resize.
        for (split, r) in self.grid.splits(area, GAP) {
            let icon = match split {
                layout::Split::Columns(_) => CursorIcon::ResizeHorizontal,
                layout::Split::Rows(..) => CursorIcon::ResizeVertical,
            };
            let resp = ui
                .interact(r, egui::Id::unique(("split", split)), Sense::drag())
                .on_hover_and_drag_cursor(icon);
            if resp.hovered() || resp.dragged() {
                let c = r.center();
                let line = if r.width() < r.height() {
                    [egui::pos2(c.x, r.top()), egui::pos2(c.x, r.bottom())]
                } else {
                    [egui::pos2(r.left(), c.y), egui::pos2(r.right(), c.y)]
                };
                ui.painter()
                    .line_segment(line, Stroke::new(2.0, ACCENT.get(dark)));
            }
            if resp.dragged() {
                self.grid.drag(split, resp.drag_delta(), area, GAP);
            }
        }

        // Moving a tile: show where it would land; drop on release.
        if let Some(m) = self.moving {
            let ctx = ui.ctx().clone();
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            let target = ctx
                .pointer_hover_pos()
                .and_then(|p| drop_target(&rects, p))
                .filter(|(place, _)| !matches!(place, Place::Left(t) | Place::Right(t) | Place::Above(t) | Place::Below(t) if *t == m));
            if let Some((_, half)) = target {
                let painter = ctx.layer_painter(egui::LayerId::new(
                    Order::Foreground,
                    egui::Id::unique("drop-target"),
                ));
                painter.rect_filled(half, 6.0, ACCENT.get(dark).gamma_multiply(0.25));
            }
            if ctx.input(|i| i.pointer.any_released()) {
                if let Some((place, _)) = target {
                    self.grid.move_tile(m, place);
                }
                self.moving = None;
            }
        }

        for (id, a) in actions {
            self.apply(id, a);
        }
    }

    fn apply(&mut self, id: TileId, action: Action) {
        let stream = self.tiles.get(&id).map(Tile::stream);
        match action {
            Action::Psd(ch) | Action::Tfr(ch) => {
                let (Some(s), Some(input)) = (stream, self.tiles.get(&id).map(Tile::input)) else {
                    return;
                };
                let kind = match action {
                    Action::Psd(_) => NewTile::Psd(vec![ch], input),
                    _ => NewTile::Tfr(ch, input),
                };
                // Spectra gather in one column: below the newest spectral
                // tile, or in a new column right of this tile.
                let place = self
                    .tiles
                    .iter()
                    .rev()
                    .find(|(t, tile)| tile.is_spectral() && self.grid.contains(**t))
                    .map_or(Place::Right(id), |(t, _)| Place::Below(*t));
                self.add_tile(Pick::Slot(s), place, kind);
            }
            Action::AddToPsd(target, ch) => {
                if let Some(Tile::Psd(t)) = self.tiles.get_mut(&target) {
                    t.add_channel(ch);
                }
            }
            Action::Close => self.close_tile(id),
            Action::StartMove => self.moving = Some(id),
            Action::Focus => self.focused = Some(id),
            Action::Select(ch) => {
                if let Some(s) = stream {
                    self.selected = if self.selected == Some((s, ch)) {
                        None
                    } else {
                        Some((s, ch))
                    };
                }
            }
            Action::Hide(ch) => {
                if let Some(slot) = stream.and_then(|s| self.slot_mut(s)) {
                    slot.set_hidden(ch, true);
                }
            }
            Action::ToggleCar(ch) => {
                let mains = f64::from(self.mains_hz);
                if let Some(slot) = stream.and_then(|s| self.slot_mut(s)) {
                    slot.toggle_car_exclusion(ch, mains);
                }
            }
            Action::ShowAll => {
                if let Some(slot) = stream.and_then(|s| self.slot_mut(s)) {
                    slot.update_hidden(|_, _| false);
                }
            }
            Action::OpenChannels => {
                self.panel = Some(Panel::Streams);
                self.panel_stream = stream;
                self.refresh();
            }
            Action::Pan(d) => self.pan(d),
            Action::Zoom(f) => self.zoom(f),
        }
    }
}

/// Values per second a stream delivers (to pick the busiest one).
fn load(f: &Found) -> f64 {
    f.meta.rate * f.meta.channels as f64
}

impl eframe::App for App {
    /// Called by eframe for every frame. (While the window is minimized
    /// eframe runs no frames at all.)
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let started = Instant::now();
        let ctx = ui.ctx().clone();
        if self.gpu.is_none()
            && let Some(rs) = frame.wgpu_render_state()
        {
            let info = rs.adapter.get_info();
            let software = info.device_type == wgpu::DeviceType::Cpu;
            if software {
                self.fps_cap = 30.0; // AGENTS.md default on a software adapter
            }
            self.gpu = Some(Gpu {
                name: info.name,
                software,
                high_perf: self.high_perf,
                // `MSAA_SAMPLES`: egui's render pass, which the traces draw
                // into, must have the same sample count as the pipeline.
                traces: TraceRenderer::new(
                    &rs.adapter,
                    &rs.device,
                    &rs.queue,
                    rs.target_format,
                    MSAA_SAMPLES,
                ),
            });
        }
        self.poll_discovery();
        self.check_subscriptions();
        self.playback.poll(self.lsl.as_ref().ok());
        if std::mem::take(&mut self.playback.lookup) {
            self.refresh();
        }
        // An XDF file dropped onto the window is opened for playback.
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let (Some(path), Ok(lsl)) = (dropped, &self.lsl) {
            self.playback.open(lsl, &path);
            self.tab = Tab::Playback;
        }
        if self.playback.animating() {
            // The position and the indexing spinner move by themselves;
            // 10 Hz is plenty for a clock and a seek bar.
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.next_lookup.is_some_and(|t| Instant::now() >= t) {
            self.next_lookup = None;
            self.refresh();
        }
        let mains = f64::from(self.mains_hz);
        for slot in &mut self.slots {
            slot.poll_channels();
            slot.resolve_pending(mains);
            slot.apply_filters();
        }
        self.update_end_time();
        self.shortcuts(&ctx);
        self.tick_workspace(&ctx);

        let dark = ctx.theme() == egui::Theme::Dark;
        // `Style` is shared behind an `Arc`: cloning it copies a pointer.
        let style = ui.style().clone();
        let bar = |m: i8| {
            egui::Frame::side_top_panel(&style).inner_margin(egui::Margin::symmetric(12, m))
        };
        egui::Panel::top("tabs")
            .frame(bar(2))
            .show(ui, |ui| self.tab_bar(ui));
        match self.tab {
            Tab::Viz => {
                egui::Panel::top("quick")
                    .frame(bar(8))
                    .show(ui, |ui| self.quick_bar(ui));
            }
            Tab::Playback => {
                egui::Panel::top("playback-file")
                    .frame(bar(8))
                    .show(ui, |ui| self.playback.file_bar(ui, self.lsl.as_ref().ok()));
            }
        }
        egui::Panel::bottom("status")
            .frame(bar(4))
            .show(ui, |ui| self.status_bar(ui));
        // Time spent in the tiles, for the status bar's "UI … (tiles …)".
        let mut tiles_time = Duration::ZERO;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(CANVAS.get(dark)).inner_margin(GAP))
            .show(ui, |ui| match self.tab {
                Tab::Viz => {
                    let t = Instant::now();
                    self.canvas(ui);
                    tiles_time = t.elapsed();
                }
                Tab::Playback => self.playback.tab(ui),
            });
        if self.tab == Tab::Viz {
            self.panels(&ctx);
            self.add_tile_dialog(&ctx);
        }

        // Redraw policy: live data → next frame 1/fps_cap after *this
        // frame's start* (a deadline: measuring from now would add this
        // frame's own work to every period, ≈ 54 instead of 60 fps);
        // otherwise once per second for the status bar, or on input.
        // Minimized: nothing at all.
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if !minimized {
            let live = self.tab == Tab::Viz
                && !self.time.frozen
                && self.slots.iter().any(|s| s.sub.is_some());
            let mut after = if live {
                (started + Duration::from_secs_f64(1.0 / self.fps_cap))
                    .saturating_duration_since(Instant::now())
            } else {
                Duration::from_secs(1)
            };
            if let Some(t) = self.next_lookup {
                after = after.min(t.saturating_duration_since(Instant::now()));
            }
            ctx.request_repaint_after(after);
        }
        let values = self
            .slots
            .iter()
            .filter_map(|s| {
                let sub = s.sub.as_ref()?;
                Some(
                    sub.stats.samples.load(std::sync::atomic::Ordering::Relaxed)
                        * s.meta.channels as u64,
                )
            })
            .sum();
        self.meter.frame(started.elapsed(), tiles_time, values);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        CANVAS.get(visuals.dark_mode).to_normalized_gamma_f32()
    }
}

/// Shows `add` in a floating box below `anchor` (a button), over the
/// canvas, which is not laid out again (UI.md §3.2). Returns `false` when it
/// should close: Esc, or a click outside both the box and the button.
/// (Clicking the button itself is left to the button, which toggles.)
pub fn dropdown(
    ctx: &egui::Context,
    id: egui::Id,
    anchor: Rect,
    align_right: bool,
    add: impl FnOnce(&mut Ui),
) -> bool {
    let (pos, pivot) = if align_right {
        (anchor.right_bottom() + vec2(0.0, 6.0), Align2::RIGHT_TOP)
    } else {
        (anchor.left_bottom() + vec2(0.0, 6.0), Align2::LEFT_TOP)
    };
    let area = egui::Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(pos)
        .pivot(pivot)
        .constrain(true)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .inner_margin(14.0)
                .show(ui, add);
        });
    let rect = area.response.rect;
    // A combo box opened inside the box lives in its own layer: clicks in
    // it must not close the box.
    let close = !egui::Popup::is_any_open(ctx)
        && ctx.input(|i| {
            i.key_pressed(Key::Escape)
                || (i.pointer.any_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !rect.contains(p) && !anchor.contains(p)))
        });
    !close
}

/// Frames per second, UI time per frame and channel values per second,
/// updated once per second.
struct Meter {
    since: Instant,
    frames: u32,
    busy: Duration,
    /// Part of `busy` spent drawing the tiles.
    tiles: Duration,
    values_then: u64,
    fps: f64,
    ui_ms: f64,
    tiles_ms: f64,
    values_per_s: f64,
}

impl Meter {
    fn new() -> Meter {
        Meter {
            since: Instant::now(),
            frames: 0,
            busy: Duration::ZERO,
            tiles: Duration::ZERO,
            values_then: 0,
            fps: 0.0,
            ui_ms: 0.0,
            tiles_ms: 0.0,
            values_per_s: 0.0,
        }
    }

    fn frame(&mut self, ui_time: Duration, tiles_time: Duration, values: u64) {
        self.frames += 1;
        self.busy += ui_time;
        self.tiles += tiles_time;
        let dt = self.since.elapsed().as_secs_f64();
        if dt >= 1.0 {
            self.fps = f64::from(self.frames) / dt;
            self.ui_ms = self.busy.as_secs_f64() * 1e3 / f64::from(self.frames);
            self.tiles_ms = self.tiles.as_secs_f64() * 1e3 / f64::from(self.frames);
            self.values_per_s = values.saturating_sub(self.values_then) as f64 / dt;
            self.values_then = values;
            self.frames = 0;
            self.busy = Duration::ZERO;
            self.tiles = Duration::ZERO;
            self.since = Instant::now();
        }
    }
}

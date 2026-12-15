//! Workspace files (UI.md §5): streams, tiles, layout, filters, colours,
//! display and playback preferences, as readable YAML.
//!
//! - **Format:** the structs below *are* the file format. They are kept
//!   apart from the app's own types, so the app can change inside without
//!   changing the file. Channels are named by label, streams are found again
//!   by a matcher (name + type, source id, channel count), not by a live
//!   handle.
//! - **Saving:** [`App::snapshot`] turns the app's state into a
//!   [`Workspace`]. Twice a second the app compares a fresh snapshot with
//!   what the file holds; 2 s after the last change it writes the file
//!   (atomically, on a helper thread). Nothing is written while nothing
//!   changes, and nothing at all before the workspace has a file.
//! - **Loading:** [`App::apply_workspace`] replaces the tiles. Streams that
//!   the new workspace uses too keep running (no reconnect gap, the history
//!   stays); the others stop. Channel names wait until the stream has sent
//!   its metadata.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};

use lslviz_core::Plane;

use super::colour::{Colormap, ColourMode};
use super::file_dialog::{Answer, FileDialog, start_dir};
use super::files::{Job, Poll, write_atomic};
use super::layout::{Grid, Place, TileId};
use super::playback::PlaybackPrefs;
use super::settings::Settings;
use super::spectra::{PsdTile, TfrTile};
use super::streams::{PendingChannels, Slot, StreamId, same_stream};
use super::timeseries::{Stack, TimeSeriesTile};
use super::{App, Tile};
use crate::ingest::StreamMeta;

/// The file format version this build writes and reads.
pub const VERSION: u32 = 1;
/// File name ending, offered by "Save as…".
pub const SUFFIX: &str = ".workspace.yaml";

const HEADER: &str = "# dp-lslviz workspace. Written by dp-lslviz; safe to edit by hand while the app is closed.\n\
                      # Comments other than this header are not preserved.\n";

/// Changes are written this long after the last one (UI.md §5.2).
const AUTOSAVE_AFTER: Duration = Duration::from_secs(2);
/// How often the app compares its state with the file.
const CHECK_EVERY: Duration = Duration::from_millis(500);

// ----------------------------------------------------------------------
// The file format
// ----------------------------------------------------------------------

/// A whole workspace file.
///
/// `#[serde(default)]` on a struct: missing fields take their `Default`
/// values, so a short hand-written file works. Unknown fields are ignored.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Workspace {
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub display: Display,
    pub coloring: Coloring,
    /// How tiles find their stream again, by a short key.
    pub streams: BTreeMap<String, StreamEntry>,
    pub tiles: BTreeMap<String, TileEntry>,
    /// Columns left to right, tiles top to bottom.
    pub layout: Vec<ColumnEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playback: Option<PlaybackEntry>,
}

impl Default for Workspace {
    fn default() -> Self {
        Workspace {
            version: VERSION,
            name: None,
            display: Display::default(),
            coloring: Coloring::default(),
            streams: BTreeMap::new(),
            tiles: BTreeMap::new(),
            layout: Vec::new(),
            playback: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Display {
    pub window_s: f64,
    pub mode: Mode,
    /// 50 or 60: the notch's mains frequency.
    pub mains_hz: u32,
    /// Minimum trace thickness in pixels.
    pub line_px: f32,
    pub axis_labels: bool,
    /// Draw marker streams in the tiles.
    pub markers: bool,
}

impl Default for Display {
    fn default() -> Self {
        Display {
            window_s: 10.0,
            mode: Mode::Scroll,
            mains_hz: 50,
            line_px: 1.0,
            axis_labels: true,
            markers: true,
        }
    }
}

/// `rename_all = "snake_case"`: written as `scroll` / `sweep`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Scroll,
    Sweep,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Coloring {
    pub mode: ColourName,
    pub colormap: MapName,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColourName {
    #[default]
    Uniform,
    Sequential,
    Categorical,
    ByGroup,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MapName {
    #[default]
    Viridis,
    Cividis,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    #[default]
    Filtered,
    Raw,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct StreamEntry {
    /// `match` is a Rust keyword, so the field has another name in code.
    #[serde(rename = "match")]
    pub matcher: Matcher,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_channels: Vec<String>,
    pub filters: Filters,
}

/// How a stream is recognised (UI.md §5.2).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Matcher {
    pub name: String,
    #[serde(rename = "type")]
    pub stream_type: String,
    /// Left out for republished XDF streams, so that the workspace also
    /// matches the live stream.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source_id: String,
    /// 0 or missing: any.
    pub channels: usize,
    pub rate_hz: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Filters {
    pub car: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub car_exclude: Vec<String>,
    /// `null`: off.
    pub high_pass_hz: Option<f64>,
    pub low_pass_hz: Option<f64>,
    /// Mains notch (at `display.mains_hz`, all harmonics).
    pub notch: bool,
}

/// One tile. `tag = "kind"`: the variant is written as a `kind:` field
/// next to the others (`kind: psd`), as in the design.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TileEntry {
    Timeseries(SeriesEntry),
    Psd(PsdEntry),
    Tfr(TfrEntry),
}

impl TileEntry {
    fn stream(&self) -> &str {
        match self {
            TileEntry::Timeseries(t) => &t.stream,
            TileEntry::Psd(t) => &t.stream,
            TileEntry::Tfr(t) => &t.stream,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SeriesEntry {
    pub stream: String,
    pub input: Input,
    /// Lane spacing in points; missing: all channels fit the tile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_px: Option<f32>,
    /// Factor on the fitted amplitude.
    pub gain: f32,
    /// The fitted amplitude (points per signal unit); missing: fitted to
    /// the data when it arrives.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub points_per_unit: Option<f32>,
    pub scale_bar: bool,
    /// Overrides the global colour mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coloring: Option<ColourName>,
}

impl Default for SeriesEntry {
    fn default() -> Self {
        SeriesEntry {
            stream: String::new(),
            input: Input::Filtered,
            stack_px: None,
            gain: 1.0,
            points_per_unit: None,
            scale_bar: false, // as a new tile
            coloring: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PsdEntry {
    pub stream: String,
    pub channels: Vec<String>,
    pub input: Input,
    pub freq_hz: [f64; 2],
    pub log_frequency: bool,
    pub db: bool,
    pub segment_s: f64,
    pub average_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coloring: Option<ColourName>,
}

impl Default for PsdEntry {
    fn default() -> Self {
        let t = PsdTile::new(0, Vec::new(), Plane::Filtered);
        PsdEntry {
            stream: String::new(),
            channels: Vec::new(),
            input: Input::Filtered,
            freq_hz: [t.f_lo, t.f_hi],
            log_frequency: t.log_f,
            db: t.db,
            segment_s: t.segment_s,
            average_s: t.average_s,
            coloring: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct TfrEntry {
    pub stream: String,
    pub channel: String,
    pub input: Input,
    pub freq_hz: [f64; 2],
    pub log_frequency: bool,
    pub window_s: f64,
    pub hop_s: f64,
    /// Moving average of the power over this time; 0: off.
    pub average_s: f64,
    /// Colour scale in dB; missing: fitted to the data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_range: Option<[f32; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colormap: Option<MapName>,
}

impl Default for TfrEntry {
    fn default() -> Self {
        let t = TfrTile::new(0, 0, Plane::Filtered);
        TfrEntry {
            stream: String::new(),
            channel: String::new(),
            input: Input::Filtered,
            freq_hz: [t.f_lo, t.f_hi],
            log_frequency: t.log_f,
            window_s: t.window_s,
            hop_s: t.hop_s,
            average_s: t.average_s,
            db_range: None,
            colormap: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct ColumnEntry {
    /// Share of the canvas width.
    pub width: f32,
    pub tiles: Vec<String>,
    /// Share of the column height, per tile.
    pub heights: Vec<f32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PlaybackEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_file: Option<PathBuf>,
    pub speed: f64,
    #[serde(rename = "loop")]
    pub looping: bool,
    pub auto_add_tiles: bool,
    /// Publish the playback-event marker stream.
    pub events: bool,
}

impl Default for PlaybackEntry {
    fn default() -> Self {
        PlaybackEntry {
            last_file: None,
            speed: 1.0,
            looping: false,
            auto_add_tiles: true,
            events: true,
        }
    }
}

impl Workspace {
    pub fn to_yaml(&self) -> Result<String, String> {
        yaml_serde::to_string(self)
            .map(|s| format!("{HEADER}{s}"))
            .map_err(|e| e.to_string())
    }

    pub fn from_yaml(text: &str) -> Result<Workspace, String> {
        let ws: Workspace = yaml_serde::from_str(text).map_err(|e| e.to_string())?;
        if ws.version > VERSION {
            return Err(format!(
                "written by a newer dp-lslviz (format version {}; this one reads up to {VERSION})",
                ws.version
            ));
        }
        Ok(ws)
    }

    /// Reads and checks a workspace file (blocking: call it off the UI
    /// thread, or before the window opens).
    pub fn read(path: &Path) -> Result<Workspace, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Workspace::from_yaml(&text)
    }
}

// Conversions between the file's names and the app's types.

impl From<Plane> for Input {
    fn from(p: Plane) -> Input {
        match p {
            Plane::Raw => Input::Raw,
            Plane::Filtered => Input::Filtered,
        }
    }
}

impl From<Input> for Plane {
    fn from(i: Input) -> Plane {
        match i {
            Input::Raw => Plane::Raw,
            Input::Filtered => Plane::Filtered,
        }
    }
}

impl From<ColourMode> for ColourName {
    fn from(m: ColourMode) -> ColourName {
        match m {
            ColourMode::Uniform => ColourName::Uniform,
            ColourMode::Sequential => ColourName::Sequential,
            ColourMode::Categorical => ColourName::Categorical,
            ColourMode::ByGroup => ColourName::ByGroup,
        }
    }
}

impl From<ColourName> for ColourMode {
    fn from(m: ColourName) -> ColourMode {
        match m {
            ColourName::Uniform => ColourMode::Uniform,
            ColourName::Sequential => ColourMode::Sequential,
            ColourName::Categorical => ColourMode::Categorical,
            ColourName::ByGroup => ColourMode::ByGroup,
        }
    }
}

impl From<Colormap> for MapName {
    fn from(m: Colormap) -> MapName {
        match m {
            Colormap::Viridis => MapName::Viridis,
            Colormap::Cividis => MapName::Cividis,
        }
    }
}

impl From<MapName> for Colormap {
    fn from(m: MapName) -> Colormap {
        match m {
            MapName::Viridis => Colormap::Viridis,
            MapName::Cividis => Colormap::Cividis,
        }
    }
}

impl Matcher {
    fn of(meta: &StreamMeta) -> Matcher {
        Matcher {
            name: meta.name.clone(),
            stream_type: meta.stream_type.clone(),
            source_id: if lslviz_replay::is_replay(&meta.source_id) {
                String::new()
            } else {
                meta.source_id.clone()
            },
            channels: meta.channels,
            rate_hz: meta.rate,
        }
    }

    /// The metadata a waiting slot starts with (the rest comes when the
    /// stream is found).
    fn meta(&self) -> StreamMeta {
        StreamMeta {
            name: self.name.clone(),
            stream_type: self.stream_type.clone(),
            channels: self.channels,
            rate: self.rate_hz,
            hostname: String::new(),
            source_id: self.source_id.clone(),
            uid: String::new(),
        }
    }
}

impl StreamEntry {
    fn of(slot: &Slot) -> StreamEntry {
        let f = &slot.filter_ui;
        // Names still waiting for the stream are kept as they are.
        let (hidden, exclude) = match &slot.pending {
            Some(p) => (p.hidden.clone(), p.car_exclude.clone()),
            None => (
                slot.names(slot.hidden()),
                slot.names(f.car_exclude.iter().copied()),
            ),
        };
        StreamEntry {
            matcher: Matcher::of(&slot.meta),
            hidden_channels: hidden,
            filters: Filters {
                car: f.car,
                car_exclude: exclude,
                high_pass_hz: f.high_pass.then_some(f.high_pass_hz),
                low_pass_hz: f.low_pass.then_some(f.low_pass_hz),
                notch: f.notch,
            },
        }
    }
}

/// `text` as a short key: `ECoG-Amp 2` → `ecog-amp-2`.
fn slug(text: &str) -> String {
    let mut s = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            s.extend(c.to_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "stream".into() } else { s }
}

/// `base`, or `base-2`, `base-3`, … if taken.
fn unique(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|i| format!("{base}-{i}"))
        .find(|k| !taken(k))
        .expect("an unbounded range always yields a free key")
}

/// Rounds a share or size for a readable file (3 decimals).
fn tidy(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

// ----------------------------------------------------------------------
// The app's side: state, snapshot, apply, autosave
// ----------------------------------------------------------------------

/// A write in progress: the job, what it writes, and where.
type Writing = (Job<Result<(), String>>, Workspace, PathBuf);

/// What the user asked a file dialog for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    Open,
    SaveAs,
}

/// The workspace file and settings.yaml, as the app tracks them.
pub struct WorkspaceFile {
    /// Where changes go. `None` until Save as…, Open… or `--workspace`.
    pub path: Option<PathBuf>,
    /// The workspace's `name:` (kept as loaded).
    name: Option<String>,
    /// What `path` holds now, as last written or read.
    saved: Option<Workspace>,
    /// Take the next snapshot as what the file holds (after loading: the
    /// app's view of a hand-edited file needn't be written back at once).
    adopt_next: bool,
    /// The previous snapshot and when it last changed (the debounce).
    last: Option<Workspace>,
    changed_at: Option<Instant>,
    checked_at: Option<Instant>,
    /// The app differs from the file (or there is no file).
    pub dirty: bool,
    writing: Option<Writing>,
    /// A file being read for Open… / Recent.
    loading: Option<(Job<Result<Workspace, String>>, PathBuf)>,
    dialog: Option<(FileDialog, Purpose)>,
    /// The latest problem, shown next to the Workspace menu.
    pub error: Option<String>,

    pub settings: Settings,
    settings_saved: Settings,
    /// `None`: settings aren't saved (no config folder, or a broken file).
    settings_path: Option<PathBuf>,
    settings_writing: Option<(Job<Result<(), String>>, Settings)>,
    pub settings_error: Option<String>,
}

/// What `gui::run` read before the window opened.
pub struct Startup {
    pub settings: Settings,
    pub settings_path: Option<PathBuf>,
    pub settings_error: Option<String>,
    /// The workspace to open, and what reading it gave.
    pub workspace: Option<(PathBuf, Result<Workspace, String>)>,
}

impl Startup {
    /// Reads settings.yaml and the workspace to start with: `--workspace`,
    /// else the default workspace. (Blocking; runs before the window.)
    pub fn read(workspace: Option<PathBuf>) -> Startup {
        let (settings, settings_path, settings_error) = super::settings::load();
        let workspace = workspace
            .or_else(|| settings.default_workspace.clone())
            .map(|p| {
                let ws = Workspace::read(&p);
                (p, ws)
            });
        Startup {
            settings,
            settings_path,
            settings_error,
            workspace,
        }
    }
}

impl WorkspaceFile {
    pub fn new(
        settings: Settings,
        settings_path: Option<PathBuf>,
        settings_error: Option<String>,
    ) -> Self {
        WorkspaceFile {
            path: None,
            name: None,
            saved: None,
            adopt_next: false,
            last: None,
            changed_at: None,
            checked_at: None,
            dirty: false,
            writing: None,
            loading: None,
            dialog: None,
            error: None,
            settings_saved: settings.clone(),
            settings,
            settings_path,
            settings_writing: None,
            settings_error,
        }
    }

    /// The file's name for the tab bar.
    pub fn title(&self) -> Option<String> {
        let p = self.path.as_ref()?;
        let name = p.file_name()?.to_string_lossy();
        Some(name.strip_suffix(SUFFIX).unwrap_or(&name).to_string())
    }

    /// Whether the settings can be saved.
    pub fn can_save_settings(&self) -> bool {
        self.settings_path.is_some()
    }

    /// A file operation is under way (the menu waits).
    pub fn busy(&self) -> bool {
        self.dialog.is_some() || self.loading.is_some()
    }
}

impl App {
    /// The app's state as a workspace file.
    pub(super) fn snapshot(&self) -> Workspace {
        let mut streams: BTreeMap<String, StreamEntry> = BTreeMap::new();
        let mut keys: BTreeMap<StreamId, String> = BTreeMap::new();
        for slot in &self.slots {
            let key = unique(&slug(&slot.meta.name), |k| streams.contains_key(k));
            streams.insert(key.clone(), StreamEntry::of(slot));
            keys.insert(slot.id, key);
        }
        let mut tiles: BTreeMap<String, TileEntry> = BTreeMap::new();
        let mut layout = Vec::new();
        let (mut n_psd, mut n_tfr) = (0, 0);
        for (width, ids, heights) in self.grid.columns() {
            let mut column = ColumnEntry {
                width: tidy(width),
                ..ColumnEntry::default()
            };
            for (&id, &height) in ids.iter().zip(heights) {
                let Some(tile) = self.tiles.get(&id) else {
                    continue;
                };
                let (Some(stream), Some(slot)) =
                    (keys.get(&tile.stream()), self.slot(tile.stream()))
                else {
                    continue;
                };
                let (base, entry) = match tile {
                    Tile::Series(t) => {
                        let (ppu, gain) = t.amplitude();
                        let entry = SeriesEntry {
                            stream: stream.clone(),
                            input: t.input.into(),
                            stack_px: match t.stack {
                                Stack::Fit => None,
                                Stack::Px(p) => Some(tidy(p)),
                            },
                            gain,
                            points_per_unit: ppu,
                            scale_bar: t.scale_bar,
                            coloring: t.colour.map(Into::into),
                        };
                        (format!("ts-{stream}"), TileEntry::Timeseries(entry))
                    }
                    Tile::Psd(t) => {
                        n_psd += 1;
                        let entry = PsdEntry {
                            stream: stream.clone(),
                            channels: t
                                .pending
                                .clone()
                                .unwrap_or_else(|| slot.names(t.channels.iter().copied())),
                            input: t.input.into(),
                            freq_hz: [t.f_lo, t.f_hi],
                            log_frequency: t.log_f,
                            db: t.db,
                            segment_s: t.segment_s,
                            average_s: t.average_s,
                            coloring: t.colour.map(Into::into),
                        };
                        (format!("psd-{n_psd}"), TileEntry::Psd(entry))
                    }
                    Tile::Tfr(t) => {
                        n_tfr += 1;
                        let entry = TfrEntry {
                            stream: stream.clone(),
                            channel: t.pending.clone().unwrap_or_else(|| {
                                slot.labels.get(t.channel).cloned().unwrap_or_default()
                            }),
                            input: t.input.into(),
                            freq_hz: [t.f_lo, t.f_hi],
                            log_frequency: t.log_f,
                            window_s: t.window_s,
                            hop_s: t.hop_s,
                            average_s: t.average_s,
                            db_range: t.db_range.map(|(lo, hi)| [lo, hi]),
                            colormap: t.colormap.map(Into::into),
                        };
                        (format!("tfr-{n_tfr}"), TileEntry::Tfr(entry))
                    }
                };
                let key = unique(&base, |k| tiles.contains_key(k));
                tiles.insert(key.clone(), entry);
                column.tiles.push(key);
                column.heights.push(tidy(height));
            }
            if !column.tiles.is_empty() {
                layout.push(column);
            }
        }
        let prefs = self.playback.prefs();
        Workspace {
            version: VERSION,
            name: self.ws.name.clone(),
            display: Display {
                window_s: self.time.window_s,
                mode: if self.time.sweep {
                    Mode::Sweep
                } else {
                    Mode::Scroll
                },
                mains_hz: self.mains_hz,
                line_px: self.line_px,
                axis_labels: self.axis_labels,
                markers: self.show_markers,
            },
            coloring: Coloring {
                mode: self.colour.into(),
                colormap: self.colormap.into(),
            },
            streams,
            tiles,
            layout,
            playback: Some(PlaybackEntry {
                last_file: prefs.last_file,
                speed: prefs.speed,
                looping: prefs.looping,
                auto_add_tiles: prefs.auto_add,
                events: prefs.events,
            }),
        }
    }

    /// Replaces the tiles and settings with `ws`. Streams it uses keep
    /// running if they are subscribed already; the others stop.
    pub(super) fn apply_workspace(&mut self, ws: Workspace) {
        let d = &ws.display;
        self.time.window_s = d.window_s.clamp(0.05, super::HISTORY_S);
        self.time.sweep = d.mode == Mode::Sweep;
        self.time.frozen = false;
        self.time.frozen_at = None;
        self.time.pan_s = 0.0;
        if d.mains_hz == 50 || d.mains_hz == 60 {
            self.mains_hz = d.mains_hz;
        }
        if d.line_px.is_finite() && d.line_px > 0.0 {
            self.line_px = d.line_px.min(8.0);
        }
        self.axis_labels = d.axis_labels;
        self.show_markers = d.markers;
        self.colour = ws.coloring.mode.into();
        self.colormap = ws.coloring.colormap.into();
        let mains = f64::from(self.mains_hz);

        // Streams: reuse a running slot that matches, else a waiting one.
        let mut old = std::mem::take(&mut self.slots);
        let mut ids: BTreeMap<&str, StreamId> = BTreeMap::new();
        for (key, entry) in &ws.streams {
            let meta = entry.matcher.meta();
            let mut slot = match old.iter().position(|s| same_stream(&meta, &s.meta)) {
                Some(i) => old.remove(i),
                None => {
                    let id = self.next_stream;
                    self.next_stream += 1;
                    Slot::new(id, meta)
                }
            };
            let f = &entry.filters;
            let ui = &mut slot.filter_ui;
            ui.car = f.car;
            ui.notch = f.notch;
            ui.high_pass = f.high_pass_hz.is_some();
            if let Some(hz) = f.high_pass_hz {
                ui.high_pass_hz = hz;
            }
            ui.low_pass = f.low_pass_hz.is_some();
            if let Some(hz) = f.low_pass_hz {
                ui.low_pass_hz = hz;
            }
            ui.car_exclude.clear();
            slot.pending = Some(PendingChannels {
                hidden: entry.hidden_channels.clone(),
                car_exclude: f.car_exclude.clone(),
            });
            slot.commit_filters(mains);
            slot.resolve_pending(mains); // at once if the names are known
            ids.insert(key, slot.id);
            self.slots.push(slot);
        }
        // Dropping the unused slots stops their ingest threads (without
        // waiting); their streams are listed as found again.
        drop(old);
        // Waiting slots whose stream was found already connect now.
        for i in 0..self.slots.len() {
            if self.slots[i].sub.is_none()
                && let Some(j) = self.found.iter().position(|f| self.slots[i].matches(f))
            {
                let f = self.found.remove(j);
                self.subscribe(i, f);
            }
        }

        // Tiles.
        self.tiles.clear();
        self.focused = None;
        self.moving = None;
        self.selected = None;
        let mut tile_ids: BTreeMap<&str, TileId> = BTreeMap::new();
        for (key, entry) in &ws.tiles {
            let Some(&stream) = ids.get(entry.stream()) else {
                log::warn!(
                    "workspace: tile {key} refers to unknown stream {:?}; left out",
                    entry.stream()
                );
                continue;
            };
            let tile = match entry {
                TileEntry::Timeseries(e) => {
                    let mut t = TimeSeriesTile::new(stream);
                    t.input = e.input.into();
                    t.stack = e.stack_px.map_or(Stack::Fit, Stack::Px);
                    t.restore_amplitude(e.points_per_unit, e.gain);
                    t.scale_bar = e.scale_bar;
                    t.colour = e.coloring.map(Into::into);
                    Tile::Series(t)
                }
                TileEntry::Psd(e) => {
                    let mut t = PsdTile::new(stream, Vec::new(), e.input.into());
                    t.pending = Some(e.channels.clone());
                    [t.f_lo, t.f_hi] = e.freq_hz;
                    t.log_f = e.log_frequency;
                    t.db = e.db;
                    t.segment_s = e.segment_s;
                    t.average_s = e.average_s.clamp(1.0, 10.0);
                    t.colour = e.coloring.map(Into::into);
                    Tile::Psd(t)
                }
                TileEntry::Tfr(e) => {
                    let mut t = TfrTile::new(stream, 0, e.input.into());
                    t.pending = Some(e.channel.clone());
                    [t.f_lo, t.f_hi] = e.freq_hz;
                    t.log_f = e.log_frequency;
                    t.window_s = e.window_s;
                    t.hop_s = e.hop_s;
                    t.average_s = e.average_s.clamp(0.0, 1.0);
                    t.db_range = e.db_range.map(|[lo, hi]| (lo, hi));
                    t.colormap = e.colormap.map(Into::into);
                    Tile::Tfr(t)
                }
            };
            let id = self.next_tile;
            self.next_tile += 1;
            self.tiles.insert(id, tile);
            tile_ids.insert(key, id);
        }

        // Layout; tiles it doesn't place get a column each at the right.
        let mut placed: Vec<TileId> = Vec::new();
        let mut columns = Vec::new();
        for c in &ws.layout {
            let mut tiles = Vec::new();
            let mut heights = Vec::new();
            for (i, key) in c.tiles.iter().enumerate() {
                if let Some(&id) = tile_ids.get(key.as_str())
                    && !placed.contains(&id)
                {
                    placed.push(id);
                    tiles.push(id);
                    heights.push(c.heights.get(i).copied().unwrap_or(f32::NAN));
                }
            }
            columns.push((c.width, tiles, heights));
        }
        self.grid = Grid::from_columns(columns);
        for &id in tile_ids.values() {
            if !self.grid.contains(id) {
                self.grid.insert(id, Place::NewColumn);
            }
        }
        // An empty workspace behaves like the built-in default.
        self.auto_add = self.tiles.is_empty();

        if let Some(p) = &ws.playback {
            self.playback.restore(&PlaybackPrefs {
                last_file: p.last_file.clone(),
                speed: p.speed,
                looping: p.looping,
                auto_add: p.auto_add_tiles,
                events: p.events,
            });
        }
        self.ws.name = ws.name;
        self.schedule_lookup();
        self.refresh();
    }

    /// Opens `ws`, read from `path`, as the current workspace.
    pub(super) fn adopt_workspace(&mut self, path: PathBuf, ws: Workspace) {
        self.apply_workspace(ws);
        self.ws.settings.remember(&path);
        self.ws.path = Some(path);
        self.ws.saved = None;
        self.ws.adopt_next = true;
        self.ws.checked_at = None;
        self.ws.error = None;
    }

    /// Call once per frame: dialogs, reads and writes that finished, and
    /// (twice a second) the autosave check.
    pub(super) fn tick_workspace(&mut self, ctx: &egui::Context) {
        self.poll_workspace_jobs(ctx);
        let now = Instant::now();
        if self.ws.checked_at.is_some_and(|t| now - t < CHECK_EVERY) {
            return;
        }
        self.ws.checked_at = Some(now);
        self.sync_settings(ctx);

        let snap = self.snapshot();
        if std::mem::take(&mut self.ws.adopt_next) {
            self.ws.saved = Some(snap.clone());
        }
        if self.ws.last.as_ref() != Some(&snap) {
            self.ws.changed_at = Some(now);
            self.ws.last = Some(snap.clone());
        }
        self.ws.dirty = self.ws.saved.as_ref() != Some(&snap);
        let quiet = self.ws.changed_at.is_none_or(|t| now - t >= AUTOSAVE_AFTER);
        if self.ws.dirty && quiet && self.ws.path.is_some() && self.ws.writing.is_none() {
            self.write_workspace(ctx, snap);
        }
    }

    /// Writes `snap` to the workspace's file, on a helper thread.
    fn write_workspace(&mut self, ctx: &egui::Context, snap: Workspace) {
        let Some(path) = self.ws.path.clone() else {
            return;
        };
        let text = match snap.to_yaml() {
            Ok(t) => t,
            Err(e) => {
                self.ws.error = Some(format!("cannot write the workspace: {e}"));
                return;
            }
        };
        let target = path.clone();
        let job = Job::spawn(ctx, move || {
            write_atomic(&target, &text)
                .map_err(|e| format!("cannot save {}: {e}", target.display()))
        });
        self.ws.writing = Some((job, snap, path));
    }

    /// Takes the results of dialogs, reads and writes.
    fn poll_workspace_jobs(&mut self, ctx: &egui::Context) {
        if let Some((job, snap, path)) = &self.ws.writing {
            match job.poll() {
                Poll::Running => {}
                Poll::Done(result) => {
                    // The file was switched meanwhile: this write was the
                    // old file's last one.
                    if self.ws.path.as_ref() == Some(path) {
                        match result {
                            Ok(()) => {
                                self.ws.saved = Some(snap.clone());
                                self.ws.error = None;
                            }
                            Err(e) => {
                                log::warn!("{e}");
                                self.ws.error = Some(e);
                            }
                        }
                    }
                    self.ws.writing = None;
                }
                Poll::Lost => {
                    self.ws.error = Some("saving the workspace failed".into());
                    self.ws.writing = None;
                }
            }
        }
        if let Some((job, _)) = &self.ws.loading {
            match job.poll() {
                Poll::Running => {}
                Poll::Done(result) => {
                    let Some((_, path)) = self.ws.loading.take() else {
                        return;
                    };
                    match result {
                        Ok(ws) => self.adopt_workspace(path, ws),
                        Err(e) => {
                            let msg = format!("cannot open {}: {e}", path.display());
                            log::warn!("{msg}");
                            self.ws.error = Some(msg);
                        }
                    }
                }
                Poll::Lost => {
                    self.ws.loading = None;
                    self.ws.error = Some("reading the workspace failed".into());
                }
            }
        }
        if let Some((dialog, purpose)) = &self.ws.dialog {
            let purpose = *purpose;
            match dialog.poll() {
                Answer::Waiting => {}
                Answer::Done(picked) => {
                    self.ws.dialog = None;
                    if let Some(path) = picked {
                        match purpose {
                            Purpose::Open => self.open_workspace(ctx, path),
                            Purpose::SaveAs => self.save_workspace_as(ctx, path),
                        }
                    }
                }
                Answer::Failed => {
                    self.ws.dialog = None;
                    self.ws.error = Some("the file dialog failed".into());
                }
            }
        }
    }

    /// Save (Ctrl+S): at once, without waiting for the autosave; Save as…
    /// if there is no file yet.
    pub(super) fn save_workspace(&mut self, ctx: &egui::Context) {
        if self.ws.path.is_none() {
            self.ask_save_as(ctx);
        } else if self.ws.writing.is_none() {
            let snap = self.snapshot();
            self.write_workspace(ctx, snap);
        } else {
            self.ws.changed_at = None; // written once the current write ends
        }
    }

    /// Opens the "Save as" dialog.
    pub(super) fn ask_save_as(&mut self, ctx: &egui::Context) {
        let dir = self
            .ws
            .path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(start_dir);
        let name = format!(
            "{}{SUFFIX}",
            self.ws.title().unwrap_or_else(|| "lab".into())
        );
        match FileDialog::save(
            ctx,
            "Save the workspace as",
            ("dp-lslviz workspaces", &["yaml", "yml"]),
            dir.as_deref(),
            &name,
        ) {
            Ok(d) => self.ws.dialog = Some((d, Purpose::SaveAs)),
            Err(e) => self.ws.error = Some(format!("cannot open the file dialog: {e}")),
        }
    }

    /// Opens the "Open" dialog.
    pub(super) fn ask_open(&mut self, ctx: &egui::Context) {
        let dir = self
            .ws
            .path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(start_dir);
        match FileDialog::open(
            ctx,
            "Open a workspace",
            ("dp-lslviz workspaces", &["yaml", "yml"]),
            dir.as_deref(),
        ) {
            Ok(d) => self.ws.dialog = Some((d, Purpose::Open)),
            Err(e) => self.ws.error = Some(format!("cannot open the file dialog: {e}")),
        }
    }

    /// Reads `path` on a helper thread; it replaces the current workspace
    /// when it arrives (if valid).
    pub(super) fn open_workspace(&mut self, ctx: &egui::Context, path: PathBuf) {
        // Pending changes of the current file are written first.
        if self.ws.dirty && self.ws.writing.is_none() {
            let snap = self.snapshot();
            self.write_workspace(ctx, snap);
        }
        let target = path.clone();
        let job = Job::spawn(ctx, move || Workspace::read(&target));
        self.ws.loading = Some((job, path));
    }

    /// Makes `path` the workspace's file and writes it at once.
    fn save_workspace_as(&mut self, ctx: &egui::Context, mut path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        if name.is_some_and(|n| !n.ends_with(".yaml") && !n.ends_with(".yml")) {
            path.as_mut_os_string().push(SUFFIX);
        }
        self.ws.settings.remember(&path);
        self.ws.path = Some(path);
        self.ws.saved = None;
        self.ws.error = None;
        self.save_workspace(ctx);
    }

    /// Writes settings.yaml when it changed (theme, recent files, default).
    fn sync_settings(&mut self, ctx: &egui::Context) {
        self.ws.settings.theme = self.theme.into();
        if let Some((job, settings)) = &self.ws.settings_writing {
            match job.poll() {
                Poll::Running => return,
                Poll::Done(Ok(())) => self.ws.settings_saved = settings.clone(),
                Poll::Done(Err(e)) => {
                    log::warn!("{e}");
                    self.ws.settings_error = Some(e);
                    self.ws.settings_path = None; // don't retry every time
                }
                Poll::Lost => self.ws.settings_path = None,
            }
            self.ws.settings_writing = None;
        }
        let Some(path) = self.ws.settings_path.clone() else {
            return;
        };
        if self.ws.settings == self.ws.settings_saved {
            return;
        }
        let settings = self.ws.settings.clone();
        match settings.to_yaml() {
            Ok(text) => {
                let job = Job::spawn(ctx, move || {
                    write_atomic(&path, &text)
                        .map_err(|e| format!("cannot save {}: {e}", path.display()))
                });
                self.ws.settings_writing = Some((job, settings));
            }
            Err(e) => self.ws.settings_error = Some(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_short_and_unique() {
        assert_eq!(slug("ECoG-Amp 2"), "ecog-amp-2");
        assert_eq!(slug("  (EEG)  "), "eeg");
        assert_eq!(slug("…"), "stream");
        let taken = ["eeg", "eeg-2"];
        assert_eq!(unique("eeg", |k| taken.contains(&k)), "eeg-3");
        assert_eq!(unique("ecog", |k| taken.contains(&k)), "ecog");
    }

    #[test]
    fn the_design_example_parses() {
        // UI.md §5.3, as far as this version implements it; fields it
        // doesn't know (uniform colour, matcher-only marker streams, …)
        // are ignored or defaulted.
        let text = r#"
version: 1
name: ECoG lab A
display:
  window_s: 10
  mode: sweep
  mains_hz: 50
streams:
  ecog:
    match: { name: ECoG-Amp, type: EEG }
    hidden_channels: [Ch99, Ch100]
    filters:
      high_pass_hz: 1.0
      notch: true
      car: true
      car_exclude: [Ch17, Ch42]
tiles:
  ts-ecog: { kind: timeseries, stream: ecog, stack_px: 14 }
  psd-1:
    kind: psd
    stream: ecog
    channels: [Ch01, Ch02, Ch05]
    freq_hz: [1, 500]
  tfr-1: { kind: tfr, stream: ecog, channel: Ch05, input: raw, db_range: [-40, 10] }
layout:
  - width: 0.65
    tiles: [ts-ecog]
    heights: [1]
  - width: 0.35
    tiles: [psd-1, tfr-1]
    heights: [0.5, 0.5]
"#;
        let ws = Workspace::from_yaml(text).expect("valid");
        assert_eq!(ws.name.as_deref(), Some("ECoG lab A"));
        assert_eq!(ws.display.mode, Mode::Sweep);
        let ecog = &ws.streams["ecog"];
        assert_eq!(ecog.matcher.channels, 0, "missing: any count");
        assert_eq!(ecog.filters.high_pass_hz, Some(1.0));
        assert_eq!(ecog.filters.car_exclude, ["Ch17", "Ch42"]);
        match &ws.tiles["ts-ecog"] {
            TileEntry::Timeseries(t) => {
                assert_eq!(t.stack_px, Some(14.0));
                assert_eq!(t.gain, 1.0, "default");
            }
            other => panic!("{other:?}"),
        }
        match &ws.tiles["tfr-1"] {
            TileEntry::Tfr(t) => {
                assert_eq!(t.input, Input::Raw);
                assert_eq!(t.db_range, Some([-40.0, 10.0]));
                assert_eq!(t.window_s, TfrEntry::default().window_s);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(ws.layout[1].tiles, ["psd-1", "tfr-1"]);
    }

    #[test]
    fn written_files_read_back_the_same() {
        let mut ws = Workspace::default();
        ws.streams.insert(
            "eeg".into(),
            StreamEntry {
                matcher: Matcher {
                    name: "EEG-64".into(),
                    stream_type: "EEG".into(),
                    source_id: "amp-1234".into(),
                    channels: 64,
                    rate_hz: 1_000.0,
                },
                hidden_channels: vec!["Fp1".into()],
                filters: Filters {
                    low_pass_hz: Some(40.0),
                    ..Filters::default()
                },
            },
        );
        ws.tiles.insert(
            "psd-1".into(),
            TileEntry::Psd(PsdEntry {
                stream: "eeg".into(),
                channels: vec!["Cz".into()],
                ..PsdEntry::default()
            }),
        );
        ws.layout.push(ColumnEntry {
            width: 1.0,
            tiles: vec!["psd-1".into()],
            heights: vec![1.0],
        });
        let text = ws.to_yaml().expect("serialize");
        assert!(text.starts_with("# dp-lslviz workspace"));
        assert!(text.contains("kind: psd"), "{text}");
        assert!(text.contains("match:"), "{text}");
        assert_eq!(Workspace::from_yaml(&text).expect("parse"), ws);
    }

    #[test]
    fn newer_versions_and_broken_files_are_refused() {
        let e = Workspace::from_yaml("version: 7\n").expect_err("newer");
        assert!(e.contains("newer"), "{e}");
        assert!(Workspace::from_yaml("tiles: [1, 2").is_err());
        assert!(Workspace::from_yaml("tiles:\n  a: { kind: hologram }\n").is_err());
    }

    #[test]
    fn replay_streams_are_saved_without_their_source_id() {
        let meta = StreamMeta {
            name: "AO".into(),
            stream_type: "EEG".into(),
            channels: 8,
            rate: 22_000.0,
            hostname: String::new(),
            source_id: format!("{}abc:3", lslviz_replay::SOURCE_PREFIX),
            uid: String::new(),
        };
        assert!(Matcher::of(&meta).source_id.is_empty());
    }
}

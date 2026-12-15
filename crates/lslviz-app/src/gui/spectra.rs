//! PSD and TFR tiles (M10, UI.md §3.3, §3.4).
//!
//! Both get their numbers from the spectral thread (`crate::spectral`):
//! each tile keeps one job there and restarts it when a setting that
//! changes the computation changes. Settings that only change the picture
//! (frequency axis, dB, colours) don't.
//!
//! - **PSD:** several channels of one stream, overlaid. Drawn with egui
//!   shapes: a few hundred points per channel, bucketed per pixel when
//!   there are more.
//! - **TFR:** one channel. The columns live in a ring texture (one texel
//!   column per STFT column, uploaded once when it arrives) that is drawn
//!   as a few textured rectangles on the shared time axis, so the TFR
//!   scrolls, sweeps, freezes and pans with the time-series tiles.
//!
//! While the view is frozen, the tiles keep their picture and the jobs
//! pause (the spectral thread pauses a job that isn't drawn for 2 s).

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CursorIcon, FontId, Layout, Mesh, Pos2, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, UiBuilder, pos2,
    vec2,
};

use lslviz_core::Plane;

use crate::ingest::Subscription;
use crate::spectral::{Handle, Kind, Plan, Request, Spectral};

use super::colour::{Colormap, ColourMode, channel_colour};
use super::layout::TileId;
use super::streams::{Slot, StreamId};
use super::theme::{ACCENT, BORDER, GRID, HIGHLIGHT, SURFACE, WARN};
use super::timeseries::{Action, DrawCtx, HEADER_H, fmt_sig, format_seconds, nice_step};
use super::{HISTORY_S, dropdown};

/// Welch segment lengths offered (rounded to a power of two in samples).
const SEGMENTS_S: [f64; 5] = [0.25, 0.5, 1.0, 2.0, 4.0];
/// STFT windows and hops offered.
const WINDOWS_S: [f64; 4] = [0.25, 0.5, 1.0, 2.0];
const HOPS_S: [f64; 4] = [0.01, 0.025, 0.05, 0.1];
/// TFR averaging choices (0: off).
const AVERAGES_S: [f64; 5] = [0.0, 0.1, 0.25, 0.5, 1.0];
/// Highest TFR frequency (UI.md §3.4).
const TFR_MAX_HZ: f64 = 200.0;
/// Most texel columns of a TFR ring: wgpu's downlevel limit is 2048.
const MAX_COLUMNS: usize = 2048;
/// The legend lists at most this many channels.
const LEGEND_MAX: usize = 12;

/// A tile's job on the spectral thread: what was asked, from which
/// store, and the handle (`None` if it couldn't start).
struct JobSlot {
    request: Request,
    store: u64,
    handle: Option<Handle>,
}

/// Keeps `job` matching `want` on `sub`'s history. Returns `true` when it
/// (re)started the job.
fn sync_job(
    job: &mut Option<JobSlot>,
    want: Request,
    sub: &Subscription,
    spectral: Option<&Spectral>,
) -> bool {
    let store = sub.store.plane(want.plane).id();
    if job
        .as_ref()
        .is_some_and(|j| j.request == want && j.store == store)
    {
        return false;
    }
    let handle = spectral.and_then(|s| s.submit(&want, &sub.store, &sub.time, &sub.stats));
    *job = Some(JobSlot {
        request: want,
        store,
        handle,
    });
    true
}

/// The tile frame and header shared by PSD and TFR tiles. `title` fills
/// the left side; returns the body and the ⚙ button's rectangle.
#[allow(clippy::too_many_arguments)] // one call per tile kind, all named
fn frame(
    ui: &mut Ui,
    id: TileId,
    rect: Rect,
    cx: &DrawCtx<'_>,
    settings_open: &mut bool,
    actions: &mut Vec<Action>,
    title: impl FnOnce(&mut Ui),
) -> (Rect, Rect) {
    ui.painter().rect(
        rect,
        6.0,
        SURFACE.get(cx.dark),
        Stroke::new(1.0, BORDER.get(cx.dark)),
        StrokeKind::Inside,
    );
    let header = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + HEADER_H));
    let handle = ui.interact(
        header,
        egui::Id::unique(("tile-move", id)),
        Sense::click_and_drag(),
    );
    if handle.drag_started() {
        actions.push(Action::StartMove);
    }
    if handle.clicked() {
        actions.push(Action::Focus);
    }
    handle.on_hover_cursor(CursorIcon::Grab);
    let mut gear = header;
    let mut hui = ui.new_child(
        UiBuilder::new()
            .id_salt(("tile-header", id))
            .max_rect(header.shrink2(vec2(10.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    title(&mut hui);
    if cx.time.frozen {
        hui.colored_label(WARN.get(cx.dark), "‖ frozen");
    }
    hui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ui
            .add(egui::Button::new("×").frame(false))
            .on_hover_text("Close tile")
            .clicked()
        {
            actions.push(Action::Close);
        }
        let g = ui
            .add(egui::Button::selectable(*settings_open, "≡").frame(false))
            .on_hover_text("Tile settings");
        if g.clicked() {
            *settings_open = !*settings_open;
        }
        gear = g.rect;
    });
    ui.painter().hline(
        rect.x_range().shrink(1.0),
        header.bottom(),
        Stroke::new(1.0, BORDER.get(cx.dark)),
    );
    let body = Rect::from_min_max(pos2(rect.left(), header.bottom()), rect.max).shrink(4.0);
    (body, gear)
}

/// A message in the middle of the body.
fn note(ui: &Ui, body: Rect, text: &str) {
    ui.painter().text(
        body.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(13.0),
        ui.visuals().weak_text_color(),
    );
}

/// The input radio buttons of the settings.
fn input_choice(ui: &mut Ui, input: &mut Plane, raw_history: bool) {
    ui.horizontal(|ui| {
        ui.radio_value(input, Plane::Filtered, "filtered");
        ui.add_enabled_ui(raw_history, |ui| {
            ui.radio_value(input, Plane::Raw, "raw");
        })
        .response
        .on_disabled_hover_text("No raw history kept (started with --raw-history 0)");
    });
}

fn seconds_text(s: f64) -> String {
    if s < 1.0 {
        format!("{} ms", (s * 1e3).round())
    } else {
        format!("{s} s")
    }
}

/// Eases a displayed range toward `target`: it widens at once (nothing
/// is cut off) and narrows slowly (no pumping).
fn ease_range(shown: &mut Option<(f32, f32)>, target: (f32, f32)) {
    let (lo, hi) = shown.get_or_insert(target);
    let narrow = 0.05;
    *lo = if target.0 < *lo {
        target.0
    } else {
        *lo + narrow * (target.0 - *lo)
    };
    *hi = if target.1 > *hi {
        target.1
    } else {
        *hi + narrow * (target.1 - *hi)
    };
}

/// A frequency axis showing `lo..hi` Hz, linear or logarithmic.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FreqScale {
    log: bool,
    lo: f64,
    hi: f64,
}

impl FreqScale {
    /// The axis' own coordinate: `ln f` on a log axis.
    fn u(&self, f: f64) -> f64 {
        if self.log { f.max(1e-9).ln() } else { f }
    }

    fn hz(&self, u: f64) -> f64 {
        if self.log { u.exp() } else { u }
    }

    /// Where `f` is on the axis: 0 at `lo`, 1 at `hi`.
    fn frac(&self, f: f64) -> f64 {
        (self.u(f) - self.u(self.lo)) / (self.u(self.hi) - self.u(self.lo))
    }

    /// The frequency at `frac` of the axis.
    fn at(&self, frac: f64) -> f64 {
        let (a, b) = (self.u(self.lo), self.u(self.hi));
        self.hz(a + frac * (b - a))
    }

    /// Grid frequencies, about one per `px` of an axis `length` long:
    /// 1-2-5 per decade on a log axis (round steps if that gives too few).
    fn ticks(&self, length: f32, px: f32) -> Vec<f64> {
        let mut out = Vec::new();
        if self.log {
            let mut decade = 10f64.powf(self.lo.log10().floor());
            while decade <= self.hi {
                for m in [1.0, 2.0, 5.0] {
                    let f = m * decade;
                    if (self.lo..=self.hi).contains(&f) {
                        out.push(f);
                    }
                }
                decade *= 10.0;
            }
            if out.len() >= 3 {
                return out;
            }
            out.clear();
        }
        let step = nice_step(self.hi - self.lo, f64::from(length / px));
        let mut f = (self.lo / step).ceil() * step;
        while f <= self.hi + 1e-9 {
            out.push(f);
            f += step;
        }
        out
    }
}

/// The shown range `range` after zooming by `factor` (< 1: in) around the
/// point at `frac` of the axis and panning by `shift` axis lengths
/// (positive: toward lower frequencies), in the axis' own scale (log or
/// linear). It stays inside `limits` and keeps a minimum width.
fn zoom_range(
    range: (f64, f64),
    log: bool,
    limits: (f64, f64),
    frac: f64,
    factor: f64,
    shift: f64,
) -> (f64, f64) {
    let s = FreqScale {
        log,
        lo: range.0,
        hi: range.1,
    };
    let (ul, uh) = (s.u(limits.0), s.u(limits.1));
    let (a, b) = (s.u(range.0.max(limits.0)), s.u(range.1.min(limits.1)));
    // At least ×1.5 on a log axis, 2 Hz on a linear one.
    let min_span = if log { 1.5f64.ln() } else { 2.0 };
    let span = ((b - a) * factor).clamp(min_span.min(uh - ul), uh - ul);
    let start = (a + frac * (b - a) - frac * span - shift * span).clamp(ul, uh - span);
    (s.hz(start), s.hz(start + span))
}

/// The first sweep wrap (a multiple of `window`) after `a`. Strictly after:
/// `(⌊a / w⌋ + 1) · w` alone can round back onto `a` when `a` is on a wrap
/// (about 1 case in 20), and a loop stepping from wrap to wrap then never
/// moves on; that froze the app while zooming time in sweep mode.
fn next_wrap(a: f64, window: f64) -> f64 {
    let wrap = ((a / window).floor() + 1.0) * window;
    if wrap > a { wrap } else { a + window }
}

/// The highest frequency a tile shows: `natural` (what its spectra reach),
/// or the stream's low-pass cutoff if lower and the tile reads filtered
/// data. Above the cutoff there is only filter roll-off. (A "raw" tile
/// reads the filtered plane too when there is no raw history.)
fn top_frequency(natural: f64, input: Plane, slot: &Slot, raw_history: bool) -> f64 {
    let filtered = input == Plane::Filtered || !raw_history;
    match slot.filters.low_pass_hz {
        Some(lp) if filtered && lp > 0.0 => natural.min(lp),
        _ => natural,
    }
}

/// The pointer, if it is over `rect` of this tile and nothing lies on top
/// (a menu, a popup, a settings window) and no button is held.
///
/// The wheel doesn't go through egui's "hovered" state: egui marks only one
/// clickable and one draggable widget as hovered, and a neighbouring widget
/// (the plot, the tile header) can take that. The position is what counts.
fn pointer_over(ui: &Ui, rect: Rect) -> Option<egui::Pos2> {
    let (p, down) = ui.input(|i| (i.pointer.hover_pos(), i.pointer.any_down()));
    let p = p?;
    (rect.contains(p) && !down && ui.ctx().layer_id_at(p) == Some(ui.layer_id())).then_some(p)
}

/// Wheel and drag on a frequency axis. `wheel`: the pointer is over the
/// area that zooms; `pinch`: Ctrl + wheel (and pinching) zooms the
/// frequencies too, not only the plain wheel. `frac` is the pointer's place
/// on the axis (0 = `lo`), `drag` how far it was dragged toward higher
/// frequencies, in axis lengths. Double-click shows everything.
#[allow(clippy::too_many_arguments)]
fn scroll_frequencies(
    ui: &Ui,
    response: &egui::Response,
    wheel: bool,
    pinch: bool,
    range: &mut (f64, f64),
    log: bool,
    limits: (f64, f64),
    frac: f64,
    drag: f64,
) {
    if response.double_clicked() {
        *range = limits;
        return;
    }
    let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
    // Wheel up (or Ctrl + wheel / pinch out) zooms in.
    let factor = if !wheel {
        1.0
    } else if zoom != 1.0 {
        if pinch { f64::from(1.0 / zoom) } else { 1.0 }
    } else {
        f64::from(-scroll.y / 200.0).exp()
    };
    let shift = if response.dragged() { -drag } else { 0.0 };
    if factor != 1.0 || shift != 0.0 {
        *range = zoom_range(*range, log, limits, frac, factor, shift);
    }
}

// ----------------------------------------------------------------------
// PSD
// ----------------------------------------------------------------------

pub struct PsdTile {
    pub stream: StreamId,
    /// Shown channels, in the order they were added.
    pub channels: Vec<usize>,
    pub input: Plane,
    pub segment_s: f64,
    pub average_s: f64,
    /// Shown frequencies (Hz).
    pub f_lo: f64,
    pub f_hi: f64,
    pub log_f: bool,
    pub db: bool,
    /// `None`: the global colour mode (categorical if that is uniform).
    pub colour: Option<ColourMode>,
    /// Channels from a workspace file, by name, until the stream's channel
    /// names are known.
    pub pending: Option<Vec<String>>,
    settings_open: bool,
    job: Option<JobSlot>,
    /// The latest result: `bins` values per channel, in `channels` order
    /// as the job was asked.
    values: Vec<f32>,
    segments: u64,
    /// Displayed power range (dB or linear), eased.
    y: Option<(f32, f32)>,
}

impl PsdTile {
    pub fn new(stream: StreamId, channels: Vec<usize>, input: Plane) -> PsdTile {
        PsdTile {
            stream,
            channels,
            input,
            segment_s: 1.0,
            average_s: 2.0,
            f_lo: 1.0,
            f_hi: 500.0,
            log_f: true,
            db: true,
            colour: None,
            pending: None,
            settings_open: false,
            job: None,
            values: Vec::new(),
            segments: 0,
            y: None,
        }
    }

    /// Adds a channel to the overlay (no-op if it is there already).
    pub fn add_channel(&mut self, ch: usize) {
        if !self.channels.contains(&ch) {
            self.channels.push(ch);
        }
    }

    fn request(&self, rate: f64) -> Request {
        Request {
            kind: Kind::Psd {
                channels: self.channels.clone(),
                segment_s: self.segment_s,
                average_s: self.average_s,
                // Everything up to Nyquist: zooming the frequency axis
                // then never restarts the job.
                f_max: rate / 2.0,
            },
            plane: self.input,
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        rect: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        if slot.labels_ready()
            && let Some(names) = self.pending.take()
        {
            self.channels = names.iter().filter_map(|n| slot.channel(n)).collect();
        }
        let n = self.channels.len();
        let segments = self.segments;
        let raw = self.input == Plane::Raw && cx.raw_history;
        let (body, gear) = frame(
            ui,
            id,
            rect,
            cx,
            &mut self.settings_open,
            &mut actions,
            |ui| {
                ui.label(RichText::new("PSD").strong());
                ui.label(RichText::new(&slot.meta.name).strong());
                ui.label(
                    RichText::new(format!("{n} ch · {segments} segments"))
                        .monospace()
                        .weak(),
                );
                if raw {
                    ui.colored_label(ACCENT.get(cx.dark), "raw");
                }
            },
        );
        self.body(ui, id, body, slot, cx, &mut actions);
        if self.settings_open {
            self.settings_open = self.settings(ui.ctx(), id, gear, slot, cx);
        }
        actions
    }

    fn body(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        body: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
        actions: &mut Vec<Action>,
    ) {
        let Some(sub) = &slot.sub else {
            note(ui, body, &format!("Waiting for {}…", slot.meta.name));
            return;
        };
        if self.pending.is_some() {
            note(ui, body, "Waiting for the channel names…");
            return;
        }
        if self.channels.is_empty() {
            note(ui, body, "No channels: add some in the tile settings (≡).");
            return;
        }
        let want = self.request(sub.meta.rate);
        if sync_job(&mut self.job, want, sub, cx.spectral) {
            self.values.clear();
            self.segments = 0;
            self.y = None;
        }
        let Some(handle) = self.job.as_ref().and_then(|j| j.handle.as_ref()) else {
            note(ui, body, "No spectra for this stream (irregular rate?)");
            return;
        };
        let plan = handle.plan;
        if !cx.time.frozen {
            handle.touch();
            handle.drain(|f| {
                self.values.clear();
                self.values.extend_from_slice(&f.values);
                self.segments = f.first;
            });
        }
        if self.values.len() != plan.bins * self.channels.len() {
            note(ui, body, "Computing…");
            return;
        }

        // Geometry and scales.
        let weak = ui.visuals().weak_text_color();
        let axis_h = if cx.axis_labels { 16.0 } else { 0.0 };
        let plot = Rect::from_min_max(body.min + vec2(44.0, 4.0), body.max - vec2(6.0, axis_h));
        if plot.width() < 20.0 || plot.height() < 20.0 {
            return;
        }
        let top_f = top_frequency(
            (plan.bins - 1) as f64 * plan.df,
            self.input,
            slot,
            cx.raw_history,
        );
        // The plot (and the axis below it) scroll the frequencies. Created
        // before the legend, so that the legend's own clicks win.
        let limits = (if self.log_f { plan.df } else { 0.0 }, top_f);
        let scroll_area = Rect::from_min_max(plot.min, pos2(plot.right(), body.bottom()));
        let response = ui
            .interact(
                scroll_area,
                egui::Id::unique(("psd-body", id)),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        let over = pointer_over(ui, scroll_area);
        if let Some(p) = over.or(response.interact_pointer_pos()) {
            let mut range = (self.f_lo.max(limits.0), self.f_hi.min(limits.1));
            let frac = f64::from((p.x - plot.left()) / plot.width());
            let drag = f64::from(-response.drag_delta().x / plot.width());
            scroll_frequencies(
                ui,
                &response,
                over.is_some(),
                true,
                &mut range,
                self.log_f,
                limits,
                frac,
                drag,
            );
            (self.f_lo, self.f_hi) = range;
        }
        if response.clicked() {
            actions.push(Action::Focus);
        }
        let f_lo = self.f_lo.max(limits.0);
        let f_hi = self.f_hi.min(top_f);
        if f_hi <= f_lo {
            note(ui, body, "Empty frequency range: see the tile settings (≡)");
            return;
        }
        let (a, b) = if self.log_f {
            (f_lo.ln(), f_hi.ln())
        } else {
            (f_lo, f_hi)
        };
        let x_of = |f: f64| {
            let v = if self.log_f { f.max(1e-9).ln() } else { f };
            plot.left() + ((v - a) / (b - a)) as f32 * plot.width()
        };
        let f_at = |x: f32| {
            let v = a + f64::from((x - plot.left()) / plot.width()) * (b - a);
            if self.log_f { v.exp() } else { v }
        };
        // Bins inside the range; at least one, also when zoomed in to less
        // than one bin.
        let k1 = ((f_hi / plan.df).floor() as usize).min(plan.bins - 1);
        let k0 = ((f_lo / plan.df).ceil() as usize).min(k1);
        let db = self.db;
        let level = |v: f32| {
            if db { 10.0 * v.max(1e-30).log10() } else { v }
        };
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for row in self.values.chunks_exact(plan.bins) {
            for &v in &row[k0..=k1] {
                let y = level(v);
                if y.is_finite() {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
            }
        }
        if lo.is_finite() {
            let target = if db {
                (lo - 3.0, hi + 3.0)
            } else {
                (0.0, hi * 1.05 + f32::EPSILON)
            };
            ease_range(&mut self.y, target);
        }
        let (y_lo, y_hi) = self.y.unwrap_or((0.0, 1.0));
        let y_span = (y_hi - y_lo).max(1e-12);
        let y_of = |y: f32| plot.bottom() - (y - y_lo) / y_span * plot.height();

        // Grid and axes.
        let painter = ui.painter_at(body);
        let grid = Stroke::new(1.0, GRID.get(cx.dark));
        let font = FontId::monospace(10.5);
        let mut last_label = f32::NEG_INFINITY;
        let mut x_tick = |f: f64, label: bool| {
            let x = x_of(f);
            painter.vline(x, plot.y_range(), grid);
            if label && cx.axis_labels && x - last_label > 34.0 {
                painter.text(
                    pos2(x, plot.bottom() + 2.0),
                    Align2::CENTER_TOP,
                    fmt_sig(f as f32),
                    font.clone(),
                    weak,
                );
                last_label = x;
            }
        };
        let scale = FreqScale {
            log: self.log_f,
            lo: f_lo,
            hi: f_hi,
        };
        for f in scale.ticks(plot.width(), 70.0) {
            x_tick(f, true);
        }
        let step = nice_step(f64::from(y_span), f64::from(plot.height()) / 32.0) as f32;
        let mut y = (y_lo / step).ceil() * step;
        while y <= y_hi {
            let py = y_of(y);
            painter.hline(plot.x_range(), py, grid);
            painter.text(
                pos2(plot.left() - 4.0, py),
                Align2::RIGHT_CENTER,
                fmt_sig(y),
                font.clone(),
                weak,
            );
            y += step;
        }
        let unit = if db { "dB" } else { "/Hz" };
        painter.text(
            plot.left_top() + vec2(4.0, 2.0),
            Align2::LEFT_TOP,
            unit,
            font.clone(),
            weak,
        );
        if cx.axis_labels {
            painter.text(
                pos2(plot.right(), plot.bottom() + 2.0),
                Align2::RIGHT_TOP,
                "Hz",
                font.clone(),
                weak,
            );
        }

        // Lines: the selected channel last, on top.
        let mode = self.colour.unwrap_or(match cx.colour {
            ColourMode::Uniform => ColourMode::Categorical,
            m => m,
        });
        let selected = cx
            .selected
            .filter(|(s, _)| *s == slot.id)
            .and_then(|(_, ch)| self.channels.iter().position(|&c| c == ch));
        let colour_of = |i: usize| {
            let ch = self.channels[i];
            if Some(i) == selected {
                HIGHLIGHT.get(cx.dark)
            } else {
                channel_colour(
                    mode,
                    cx.colormap,
                    ch,
                    slot.meta.channels,
                    slot.group[ch],
                    cx.dark,
                )
            }
        };
        let lines = ui.painter_at(plot);
        let order = (0..self.channels.len())
            .filter(|&i| Some(i) != selected)
            .chain(selected);
        for i in order {
            let row = &self.values[i * plan.bins..(i + 1) * plan.bins];
            let width = if Some(i) == selected {
                cx.line_px.max(2.0)
            } else {
                cx.line_px.max(1.0)
            };
            let points = bucketed(
                k0..=k1,
                |k| x_of(k as f64 * plan.df),
                |k| y_of(level(row[k])),
            );
            lines.add(Shape::line(points, Stroke::new(width, colour_of(i))));
        }

        // Legend: click a name to select the channel (linked selection).
        let font = FontId::monospace(11.0);
        let mut y = plot.top() + 4.0;
        for (i, &ch) in self.channels.iter().enumerate().take(LEGEND_MAX) {
            let label = &slot.labels[ch];
            let galley = painter.layout_no_wrap(label.clone(), font.clone(), colour_of(i));
            let r = Rect::from_min_size(
                pos2(plot.right() - galley.size().x - 18.0, y),
                galley.size() + vec2(14.0, 0.0),
            );
            painter.rect_filled(r.expand(1.0), 2.0, SURFACE.get(cx.dark).gamma_multiply(0.8));
            painter.rect_filled(
                Rect::from_center_size(pos2(r.left() + 4.0, r.center().y), vec2(8.0, 3.0)),
                0.0,
                colour_of(i),
            );
            painter.galley(pos2(r.left() + 12.0, r.top()), galley, colour_of(i));
            if ui
                .interact(r, egui::Id::unique(("psd-legend", id, ch)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                actions.push(Action::Select(ch));
            }
            y += r.height() + 2.0;
        }
        if self.channels.len() > LEGEND_MAX {
            painter.text(
                pos2(plot.right() - 4.0, y),
                Align2::RIGHT_TOP,
                format!("+{} more", self.channels.len() - LEGEND_MAX),
                font,
                weak,
            );
        }

        // Hover read-out.
        if let Some(p) = response
            .hover_pos()
            .filter(|p| plot.contains(*p) && !cx.moving)
        {
            painter.vline(
                p.x,
                plot.y_range(),
                Stroke::new(1.0, weak.gamma_multiply(0.5)),
            );
            let k = ((f_at(p.x) / plan.df).round() as usize).clamp(k0, k1);
            let mut text = format!("{} Hz", fmt_sig((k as f64 * plan.df) as f32));
            for (i, &ch) in self.channels.iter().enumerate().take(LEGEND_MAX) {
                let v = level(self.values[i * plan.bins + k]);
                text.push_str(&format!("\n{}: {}", slot.labels[ch], fmt_sig(v)));
            }
            response.on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(text).monospace());
            });
        }
    }

    /// The ⚙ drop-down. Returns whether it stays open.
    fn settings(
        &mut self,
        ctx: &egui::Context,
        id: TileId,
        anchor: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
    ) -> bool {
        let rate = slot.meta.rate;
        dropdown(
            ctx,
            egui::Id::unique(("tile-settings", id)),
            anchor,
            true,
            |ui| {
                ui.set_width(300.0);
                ui.strong("PSD");
                ui.add_space(4.0);
                egui::Grid::new(("psd-settings-grid", id))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Input");
                        input_choice(ui, &mut self.input, cx.raw_history);
                        ui.end_row();

                        ui.label("Frequencies");
                        ui.horizontal(|ui| {
                            let top = top_frequency(rate / 2.0, self.input, slot, cx.raw_history);
                            ui.add(
                                egui::DragValue::new(&mut self.f_lo)
                                    .range(0.0..=self.f_hi)
                                    .speed(0.5)
                                    .suffix(" Hz"),
                            );
                            ui.label("…");
                            ui.add(
                                egui::DragValue::new(&mut self.f_hi)
                                    .range(self.f_lo..=top)
                                    .speed(5.0)
                                    .suffix(" Hz"),
                            );
                        });
                        ui.end_row();

                        ui.label("Frequency axis");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.log_f, true, "log");
                            ui.radio_value(&mut self.log_f, false, "linear");
                        });
                        ui.end_row();

                        ui.label("Power");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.db, true, "dB");
                            ui.radio_value(&mut self.db, false, "linear");
                        })
                        .response
                        .on_hover_text(
                            "Power spectral density: signal unit² per Hz, or that in dB",
                        );
                        ui.end_row();

                        ui.label("Segment");
                        let plan = self
                            .job
                            .as_ref()
                            .and_then(|j| j.handle.as_ref())
                            .map(|h| h.plan);
                        egui::ComboBox::from_id_salt(("psd-segment", id))
                            .selected_text(seconds_text(self.segment_s))
                            .show_ui(ui, |ui| {
                                for s in SEGMENTS_S {
                                    ui.selectable_value(&mut self.segment_s, s, seconds_text(s));
                                }
                            })
                            .response
                            .on_hover_text(match plan {
                                Some(p) => format!(
                                    "{} samples (a power of two), {} Hz resolution, 50 % overlap",
                                    p.n,
                                    fmt_sig(p.df as f32)
                                ),
                                None => "Welch segment length".into(),
                            });
                        ui.end_row();

                        ui.label("Averaging");
                        ui.add(
                            egui::Slider::new(&mut self.average_s, 1.0..=10.0)
                                .suffix(" s")
                                .max_decimals(1),
                        )
                        .on_hover_text("Time constant of the running (exponential) average");
                        ui.end_row();

                        ui.label("Colour");
                        egui::ComboBox::from_id_salt(("psd-colour", id))
                            .selected_text(self.colour.map_or("global", ColourMode::label))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.colour, None, "global");
                                for m in ColourMode::ALL {
                                    ui.selectable_value(&mut self.colour, Some(m), m.label());
                                }
                            });
                        ui.end_row();
                    });
                ui.add_space(6.0);
                ui.label(format!("Channels ({} shown)", self.channels.len()));
                if self.channels.len() > 16 {
                    ui.colored_label(
                        WARN.get(cx.dark),
                        "Many lines: hard to read; consider categorical colour.",
                    );
                }
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .id_salt(("psd-channels", id))
                    .show(ui, |ui| {
                        for (ch, label) in slot.labels.iter().enumerate() {
                            let mut on = self.channels.contains(&ch);
                            if ui.checkbox(&mut on, label).changed() {
                                if on {
                                    self.channels.push(ch);
                                } else {
                                    self.channels.retain(|&c| c != ch);
                                }
                            }
                        }
                    });
            },
        )
    }
}

/// Screen points for the bins `range`: one per bin, or, when bins are
/// denser than pixels, the lowest and highest point of each pixel column
/// (min/max decimation, as for the traces).
fn bucketed(
    range: std::ops::RangeInclusive<usize>,
    x_of: impl Fn(usize) -> f32,
    y_of: impl Fn(usize) -> f32,
) -> Vec<Pos2> {
    let mut points = Vec::with_capacity(range.clone().count().min(4_096));
    let mut bucket: Option<(f32, f32, f32)> = None; // (pixel, top, bottom)
    let flush = |b: (f32, f32, f32), points: &mut Vec<Pos2>| {
        points.push(pos2(b.0, b.1));
        if b.2 != b.1 {
            points.push(pos2(b.0, b.2));
        }
    };
    for k in range {
        let (x, y) = (x_of(k), y_of(k));
        if !y.is_finite() {
            continue;
        }
        let px = x.round();
        match &mut bucket {
            Some(b) if b.0 == px => {
                b.1 = b.1.min(y);
                b.2 = b.2.max(y);
            }
            _ => {
                if let Some(b) = bucket.take() {
                    flush(b, &mut points);
                }
                bucket = Some((px, y, y));
            }
        }
    }
    if let Some(b) = bucket {
        flush(b, &mut points);
    }
    points
}

// ----------------------------------------------------------------------
// TFR
// ----------------------------------------------------------------------

pub struct TfrTile {
    pub stream: StreamId,
    pub channel: usize,
    pub input: Plane,
    pub f_lo: f64,
    pub f_hi: f64,
    /// Logarithmic frequency axis (default linear).
    pub log_f: bool,
    pub window_s: f64,
    pub hop_s: f64,
    /// Moving average of the power over this time; 0: off (the default).
    pub average_s: f64,
    /// Colour scale in dB; `None`: fitted to the data once (and on "Fit").
    pub db_range: Option<(f32, f32)>,
    /// `None`: the global colormap.
    pub colormap: Option<Colormap>,
    /// The channel from a workspace file, by name, until the stream's
    /// channel names are known.
    pub pending: Option<String>,
    settings_open: bool,
    job: Option<JobSlot>,
    ring: Option<Ring>,
    /// The fitted range while `db_range` is `None`.
    fitted: Option<(f32, f32)>,
}

/// The TFR columns received so far, as values and as a texture.
struct Ring {
    plan: Plan,
    /// Texel columns; column `k` lives at `k % cols`.
    cols: usize,
    epoch: u32,
    /// `cols × bins` dB values, column after column.
    values: Vec<f32>,
    /// Centre time of each column (NaN: empty).
    times: Vec<f64>,
    /// Number of the newest column received.
    newest: Option<u64>,
    /// Columns `dirty.0..dirty.1` are not uploaded yet.
    dirty: Option<(u64, u64)>,
    texture: Option<TextureHandle>,
    /// What the texture was coloured with.
    coloured: Option<(f32, f32, Colormap)>,
}

impl Ring {
    fn new(plan: Plan) -> Ring {
        let cols = ((HISTORY_S / plan.hop_s()).ceil() as usize + 8).min(MAX_COLUMNS);
        Ring {
            plan,
            cols,
            epoch: 0,
            values: vec![f32::NAN; cols * plan.bins],
            times: vec![f64::NAN; cols],
            newest: None,
            dirty: None,
            texture: None,
            coloured: None,
        }
    }

    fn clear(&mut self) {
        self.values.fill(f32::NAN);
        self.times.fill(f64::NAN);
        self.newest = None;
        self.dirty = None;
        self.coloured = None;
    }

    fn add(&mut self, epoch: u32, first: u64, times: &[f64], values: &[f32]) {
        if epoch != self.epoch {
            self.epoch = epoch;
            self.clear();
        }
        let bins = self.plan.bins;
        for (i, (&t, col)) in times.iter().zip(values.chunks_exact(bins)).enumerate() {
            let k = first + i as u64;
            let p = (k % self.cols as u64) as usize;
            self.times[p] = t;
            self.values[p * bins..(p + 1) * bins].copy_from_slice(col);
        }
        let end = first + times.len() as u64;
        self.newest = Some(end - 1);
        self.dirty = Some(match self.dirty {
            Some((a, _)) => (a, end),
            None => (first, end),
        });
    }

    /// Columns `first..=newest` that are still in the ring.
    fn span(&self) -> Option<(u64, u64)> {
        let newest = self.newest?;
        Some((newest.saturating_sub(self.cols as u64 - 1), newest))
    }

    /// Colour of one value.
    fn texel(v: f32, lo: f32, hi: f32, map: Colormap) -> Color32 {
        if v.is_nan() {
            Color32::TRANSPARENT
        } else {
            map.at((v - lo) / (hi - lo).max(1e-6))
        }
    }

    /// Texels for ring positions `p0..p1`: row 0 is the highest frequency.
    fn image(&self, p0: usize, p1: usize, lo: f32, hi: f32, map: Colormap) -> ColorImage {
        let bins = self.plan.bins;
        let w = p1 - p0;
        let mut pixels = vec![Color32::TRANSPARENT; w * bins];
        for (x, p) in (p0..p1).enumerate() {
            let col = &self.values[p * bins..(p + 1) * bins];
            for (b, &v) in col.iter().enumerate() {
                pixels[(bins - 1 - b) * w + x] = Ring::texel(v, lo, hi, map);
            }
        }
        ColorImage::new([w, bins], pixels)
    }

    /// Brings the texture up to date: new columns only, or everything
    /// after a colour change.
    fn upload(&mut self, ctx: &egui::Context, id: TileId, lo: f32, hi: f32, map: Colormap) {
        let options = TextureOptions::LINEAR;
        let colours = Some((lo, hi, map));
        if self.texture.is_none() || self.coloured != colours {
            let image = self.image(0, self.cols, lo, hi, map);
            match &mut self.texture {
                Some(t) => t.set(image, options),
                None => {
                    self.texture = Some(ctx.load_texture(format!("tfr-{id}"), image, options));
                }
            }
            self.coloured = colours;
            self.dirty = None;
            return;
        }
        let Some((a, b)) = self.dirty.take() else {
            return;
        };
        // A second handle to the same texture (reference-counted), so that
        // `self` stays free for `self.image` below.
        let Some(mut texture) = self.texture.clone() else {
            return;
        };
        let cols = self.cols as u64;
        let a = a.max(b.saturating_sub(cols));
        let (pa, pb) = ((a % cols) as usize, (b % cols) as usize);
        // One or two runs of positions (the ring may wrap).
        let runs = if b - a == cols {
            [(0, self.cols), (0, 0)]
        } else if pa < pb {
            [(pa, pb), (0, 0)]
        } else {
            [(pa, self.cols), (0, pb)]
        };
        for (p0, p1) in runs {
            if p1 > p0 {
                let image = self.image(p0, p1, lo, hi, map);
                texture.set_partial([p0, 0], image, options);
            }
        }
    }

    /// A colour range covering most values in `bins` (1st to 99.5th
    /// percentile).
    fn fit(&self, bins: std::ops::Range<usize>) -> Option<(f32, f32)> {
        let all = self.plan.bins;
        let mut v: Vec<f32> = self
            .values
            .chunks_exact(all)
            .flat_map(|col| col[bins.clone()].iter().copied())
            .filter(|v| v.is_finite())
            .collect();
        if v.len() < 100 {
            return None;
        }
        v.sort_unstable_by(f32::total_cmp);
        let at = |q: f64| v[((v.len() - 1) as f64 * q) as usize];
        let (lo, hi) = (at(0.01), at(0.995));
        Some((lo, hi.max(lo + 1.0)))
    }
}

impl TfrTile {
    pub fn new(stream: StreamId, channel: usize, input: Plane) -> TfrTile {
        TfrTile {
            stream,
            channel,
            input,
            f_lo: 1.0,
            f_hi: TFR_MAX_HZ,
            log_f: false,
            window_s: 0.5,
            hop_s: 0.025,
            average_s: 0.0,
            db_range: None,
            colormap: None,
            pending: None,
            settings_open: false,
            job: None,
            ring: None,
            fitted: None,
        }
    }

    fn request(&self, rate: f64) -> Request {
        Request {
            kind: Kind::Tfr {
                channel: self.channel,
                // Always up to the maximum: zooming the frequency axis then
                // never recomputes.
                f_max: TFR_MAX_HZ.min(0.45 * rate),
                window_s: self.window_s,
                hop_s: self.hop_s,
                average_s: self.average_s,
            },
            plane: self.input,
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        rect: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        if slot.labels_ready()
            && let Some(name) = self.pending.take()
        {
            self.channel = slot.channel(&name).unwrap_or(0);
        }
        let label = slot
            .labels
            .get(self.channel)
            .map_or("?", String::as_str)
            .to_string();
        let raw = self.input == Plane::Raw && cx.raw_history;
        let scale = self.db_range.or(self.fitted);
        let (body, gear) = frame(
            ui,
            id,
            rect,
            cx,
            &mut self.settings_open,
            &mut actions,
            |ui| {
                ui.label(RichText::new("TFR").strong());
                ui.label(RichText::new(&slot.meta.name).strong());
                ui.label(RichText::new(&label).monospace());
                if let Some((lo, hi)) = scale {
                    ui.label(
                        RichText::new(format!("{lo:.0} … {hi:.0} dB"))
                            .monospace()
                            .weak(),
                    );
                }
                if raw {
                    ui.colored_label(ACCENT.get(cx.dark), "raw");
                }
            },
        );
        self.body(ui, id, body, slot, cx, &mut actions);
        if self.settings_open {
            self.settings_open = self.settings(ui.ctx(), id, gear, slot, cx);
        }
        actions
    }

    #[allow(clippy::too_many_lines)] // one drawing pass, in order
    fn body(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        body: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
        actions: &mut Vec<Action>,
    ) {
        let Some(sub) = &slot.sub else {
            note(ui, body, &format!("Waiting for {}…", slot.meta.name));
            return;
        };
        if self.pending.is_some() {
            note(ui, body, "Waiting for the channel names…");
            return;
        }
        let want = self.request(sub.meta.rate);
        if sync_job(&mut self.job, want, sub, cx.spectral) {
            self.ring = None;
            self.fitted = None;
        }
        let Some(handle) = self.job.as_ref().and_then(|j| j.handle.as_ref()) else {
            note(ui, body, "No spectra for this stream (irregular rate?)");
            return;
        };
        let plan = handle.plan;
        let ring = self.ring.get_or_insert_with(|| Ring::new(plan));
        if !cx.time.frozen {
            handle.touch();
            handle.drain(|f| ring.add(f.epoch, f.first, &f.times, &f.values));
        }
        let Some((first, newest)) = ring.span() else {
            note(ui, body, "Computing…");
            return;
        };

        // Geometry.
        let weak = ui.visuals().weak_text_color();
        let axis_h = if cx.axis_labels { 16.0 } else { 0.0 };
        let plot = Rect::from_min_max(body.min + vec2(40.0, 0.0), body.max - vec2(36.0, axis_h));
        if plot.width() < 20.0 || plot.height() < 20.0 {
            return;
        }
        let top_f = top_frequency(
            (plan.bins - 1) as f64 * plan.df,
            self.input,
            slot,
            cx.raw_history,
        );
        // The frequency axis (left of the plot) scrolls: wheel zooms around
        // the pointer, drag pans, double-click shows everything.
        let limits = (if self.log_f { plan.df.max(0.5) } else { 0.0 }, top_f);
        let axis = Rect::from_min_max(
            pos2(body.left(), plot.top()),
            pos2(plot.left(), plot.bottom()),
        );
        let axis_response = ui
            .interact(
                axis,
                egui::Id::unique(("tfr-freq-axis", id)),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(CursorIcon::ResizeVertical);
        // The plain wheel zooms the frequencies over the image too (there,
        // Ctrl + wheel zooms time and sideways scrolling pans it).
        let over = pointer_over(ui, axis.union(plot));
        if let Some(p) = over.or(axis_response.interact_pointer_pos()) {
            let mut range = (self.f_lo.max(limits.0), self.f_hi.min(limits.1));
            let frac = f64::from((plot.bottom() - p.y) / plot.height());
            let drag = f64::from(axis_response.drag_delta().y / plot.height());
            scroll_frequencies(
                ui,
                &axis_response,
                over.is_some(),
                axis.contains(p),
                &mut range,
                self.log_f,
                limits,
                frac,
                drag,
            );
            (self.f_lo, self.f_hi) = range;
        }
        let f_lo = self.f_lo.max(limits.0).min(top_f);
        let f_hi = self.f_hi.min(top_f);
        if f_hi <= f_lo {
            note(ui, body, "Empty frequency range: see the tile settings (≡)");
            return;
        }
        let scale = FreqScale {
            log: self.log_f,
            lo: f_lo,
            hi: f_hi,
        };

        // Colour scale: fitted once, unless set.
        let k0 = (f_lo / plan.df).floor() as usize;
        let k1 = ((f_hi / plan.df).ceil() as usize).min(plan.bins - 1);
        if self.db_range.is_none() && self.fitted.is_none() && newest - first >= 20 {
            self.fitted = ring.fit(k0..k1 + 1);
        }
        let (lo, hi) = self.db_range.or(self.fitted).unwrap_or((-60.0, 0.0));
        let map = self.colormap.unwrap_or(cx.colormap);
        ring.upload(ui.ctx(), id, lo, hi, map);

        // Time mapping, shared with the time-series tiles (U3).
        let t = cx.time;
        let Some(end_t) = t.end_t else {
            return;
        };
        let window = t.window_s;
        let start_t = end_t - window;
        let x_of_phase = |p: f64| plot.left() + p as f32 * plot.width();
        // Scroll: the right edge is `end_t`. Sweep: a time's place is its
        // phase in the window, as in the time-series tiles.
        let x_of = |tm: f64| {
            if t.sweep {
                x_of_phase((tm / window).rem_euclid(1.0))
            } else {
                x_of_phase(1.0 - (end_t - tm) / window)
            }
        };
        // Frequency → v of the texture (row 0 = highest bin) and → y.
        let bins = plan.bins as f64;
        let v_of = |f: f64| (((bins - 1.0) - f / plan.df + 0.5) / bins) as f32;
        // The texture's rows are linear in frequency. A log axis is drawn as
        // horizontal strips, each mapped linearly (piecewise; at 48 strips
        // the error is below a pixel row).
        let strips: Vec<(f32, f32, f32, f32)> = {
            let n = if self.log_f { 48 } else { 1 };
            (0..n)
                .map(|i| {
                    let (a, b) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
                    let y_bottom = plot.bottom() - a as f32 * plot.height();
                    let y_top = plot.bottom() - b as f32 * plot.height();
                    (y_top, y_bottom, v_of(scale.at(b)), v_of(scale.at(a)))
                })
                .collect()
        };

        // The columns as runs of evenly spaced, consecutive columns; each
        // run becomes one or a few textured rectangles.
        let hop = plan.hop_s();
        let cols = ring.cols as u64;
        let mut mesh = ring
            .texture
            .as_ref()
            .map_or_else(Mesh::default, |tex| Mesh::with_texture(tex.id()));
        let mut quad = |ta: f64, tb: f64, ua: f32, ub: f32| {
            // Clip to the window.
            let (ca, cb) = (ta.max(start_t), tb.min(end_t));
            if cb <= ca {
                return;
            }
            let u_at = |tm: f64| ua + ((tm - ta) / (tb - ta)) as f32 * (ub - ua);
            // Sweep: one piece per pass of the sweep line (split where the
            // phase wraps; that end goes to the right edge).
            // The span is at most one window, so it has at most two pieces;
            // the cap is a second guard against a stalled loop.
            let mut a = ca;
            for _ in 0..4 {
                if a >= cb {
                    break;
                }
                let wrap = if t.sweep {
                    next_wrap(a, window)
                } else {
                    f64::INFINITY
                };
                let b = wrap.min(cb);
                let xb = if b >= wrap { plot.right() } else { x_of(b) };
                for &(y_top, y_bottom, v_top, v_bottom) in &strips {
                    let rect = Rect::from_min_max(pos2(x_of(a), y_top), pos2(xb, y_bottom));
                    let uv = Rect::from_min_max(pos2(u_at(a), v_top), pos2(u_at(b), v_bottom));
                    mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
                }
                a = b;
            }
        };
        let mut run: Option<(u64, f64, u64, f64)> = None; // (k0, t0, k1, t1)
        let mut flush = |r: (u64, f64, u64, f64)| {
            let (ka, ta, kb, tb) = r;
            // Column k covers its centre ± hop/2; u is linear in time
            // within the run, except where the ring wraps.
            let per = if kb > ka {
                (tb - ta) / (kb - ka) as f64
            } else {
                hop
            };
            let mut k = ka;
            while k <= kb {
                let p = k % cols;
                let last = (k + (cols - 1 - p)).min(kb); // end of this piece
                let t0 = ta + (k - ka) as f64 * per - per / 2.0;
                let t1 = ta + (last - ka) as f64 * per + per / 2.0;
                let u0 = p as f32 / cols as f32;
                let u1 = (last % cols + 1) as f32 / cols as f32;
                quad(t0, t1, u0, u1);
                k = last + 1;
            }
        };
        for k in first..=newest {
            let tm = ring.times[(k % cols) as usize];
            if !tm.is_finite() {
                if let Some(r) = run.take() {
                    flush(r);
                }
                continue;
            }
            run = match run {
                Some((ka, ta, kb, tb)) if k == kb + 1 && (tm - tb - hop).abs() < 0.5 * hop => {
                    Some((ka, ta, k, tm))
                }
                other => {
                    if let Some(r) = other {
                        flush(r);
                    }
                    Some((k, tm, k, tm))
                }
            };
        }
        if let Some(r) = run {
            flush(r);
        }
        ui.painter_at(plot).add(Shape::mesh(mesh));

        // Time grid and labels, as in the time-series tiles.
        let painter = ui.painter_at(body);
        let grid = Stroke::new(1.0, GRID.get(cx.dark).gamma_multiply(0.6));
        let font = FontId::monospace(10.5);
        let step = nice_step(window, f64::from(plot.width()) / 90.0);
        let mut tick = 0.0;
        while tick <= window + 1e-9 {
            let frac = (tick / window) as f32;
            let x = if t.sweep {
                plot.left() + frac * plot.width()
            } else {
                plot.right() - frac * plot.width()
            };
            painter.vline(x, plot.y_range(), grid);
            if cx.axis_labels {
                let text = if t.sweep {
                    format_seconds(tick, step)
                } else if tick == 0.0 && !t.frozen {
                    "now".to_string()
                } else {
                    format!("−{}", format_seconds(tick + t.pan_s, step))
                };
                let align = if frac < 0.02 {
                    if t.sweep {
                        Align2::LEFT_TOP
                    } else {
                        Align2::RIGHT_TOP
                    }
                } else if frac > 0.98 {
                    if t.sweep {
                        Align2::RIGHT_TOP
                    } else {
                        Align2::LEFT_TOP
                    }
                } else {
                    Align2::CENTER_TOP
                };
                painter.text(
                    pos2(x, plot.bottom() + 2.0),
                    align,
                    text,
                    font.clone(),
                    weak,
                );
            }
            tick += step;
        }
        if t.sweep {
            painter.vline(
                x_of(end_t),
                plot.y_range(),
                Stroke::new(1.0, ACCENT.get(cx.dark)),
            );
        }

        // Frequency axis.
        let mut last_y = f32::INFINITY;
        for f in scale.ticks(plot.height(), 28.0) {
            let y = plot.bottom() - scale.frac(f) as f32 * plot.height();
            if last_y - y < 13.0 {
                continue; // too close to the previous label
            }
            painter.text(
                pos2(plot.left() - 4.0, y),
                Align2::RIGHT_CENTER,
                fmt_sig(f as f32),
                font.clone(),
                weak,
            );
            last_y = y;
        }
        painter.text(
            pos2(body.left(), plot.top()),
            Align2::LEFT_TOP,
            "Hz",
            font.clone(),
            weak,
        );

        // Colour bar with its dB range.
        let bar = Rect::from_min_max(
            pos2(plot.right() + 6.0, plot.top() + 6.0),
            pos2(plot.right() + 14.0, plot.bottom() - 6.0),
        );
        let steps = 32;
        for i in 0..steps {
            let f = i as f32 / steps as f32;
            let r = Rect::from_min_max(
                pos2(
                    bar.left(),
                    bar.bottom() - (f + 1.0 / steps as f32) * bar.height(),
                ),
                pos2(bar.right(), bar.bottom() - f * bar.height()),
            );
            painter.rect_filled(r, 0.0, map.at(f + 0.5 / steps as f32));
        }
        painter.text(
            bar.right_top() + vec2(2.0, -6.0),
            Align2::LEFT_TOP,
            format!("{hi:.0}"),
            font.clone(),
            weak,
        );
        painter.text(
            bar.right_bottom() + vec2(2.0, 6.0),
            Align2::LEFT_BOTTOM,
            format!("{lo:.0}"),
            font.clone(),
            weak,
        );

        // Interaction: drag pans and the wheel zooms the shared time axis,
        // as in the time-series tiles.
        let response = ui.interact(
            plot,
            egui::Id::unique(("tfr-body", id)),
            Sense::click_and_drag(),
        );
        if response.clicked() {
            actions.push(Action::Focus);
            actions.push(Action::Select(self.channel));
        }
        if response.dragged() && response.drag_delta().x != 0.0 {
            actions.push(Action::Pan(
                f64::from(response.drag_delta().x / plot.width()) * window,
            ));
        }
        if response.hovered() {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if zoom != 1.0 {
                actions.push(Action::Zoom(f64::from(1.0 / zoom)));
            } else if scroll.x != 0.0 {
                actions.push(Action::Pan(f64::from(scroll.x / plot.width()) * window));
            }
        }
        if let Some(p) = response.hover_pos().filter(|_| !cx.moving) {
            let frac = f64::from((p.x - plot.left()) / plot.width());
            let tm = if t.sweep {
                let now = (end_t / window).rem_euclid(1.0);
                end_t - (now - frac).rem_euclid(1.0) * window
            } else {
                end_t - (1.0 - frac) * window
            };
            let f = scale.at(f64::from((plot.bottom() - p.y) / plot.height()));
            let b = ((f / plan.df).round() as usize).min(plan.bins - 1);
            let value = (first..=newest)
                .map(|k| (k % cols) as usize)
                .filter(|&p| (ring.times[p] - tm).abs() <= hop / 2.0)
                .map(|p| ring.values[p * plan.bins + b])
                .next();
            let ago = end_t - tm + if t.frozen { t.pan_s } else { 0.0 };
            let mut text = format!("−{ago:.2} s   {} Hz", fmt_sig((b as f64 * plan.df) as f32));
            if let Some(v) = value.filter(|v| v.is_finite()) {
                text.push_str(&format!("\n{v:.1} dB"));
            }
            response.on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(text).monospace());
            });
        }
    }

    fn settings(
        &mut self,
        ctx: &egui::Context,
        id: TileId,
        anchor: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
    ) -> bool {
        let top = top_frequency(
            TFR_MAX_HZ.min(0.45 * slot.meta.rate),
            self.input,
            slot,
            cx.raw_history,
        );
        dropdown(
            ctx,
            egui::Id::unique(("tile-settings", id)),
            anchor,
            true,
            |ui| {
                ui.set_width(300.0);
                ui.strong("TFR");
                ui.add_space(4.0);
                egui::Grid::new(("tfr-settings-grid", id))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Channel");
                        let name = |ch: usize| slot.labels.get(ch).cloned().unwrap_or_default();
                        egui::ComboBox::from_id_salt(("tfr-channel", id))
                            .selected_text(name(self.channel))
                            .height(240.0)
                            .show_ui(ui, |ui| {
                                for ch in 0..slot.labels.len() {
                                    ui.selectable_value(&mut self.channel, ch, name(ch));
                                }
                            });
                        ui.end_row();

                        ui.label("Input");
                        input_choice(ui, &mut self.input, cx.raw_history);
                        ui.end_row();

                        ui.label("Frequencies");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::DragValue::new(&mut self.f_lo)
                                    .range(0.0..=self.f_hi)
                                    .speed(0.5)
                                    .suffix(" Hz"),
                            );
                            ui.label("…");
                            ui.add(
                                egui::DragValue::new(&mut self.f_hi)
                                    .range(self.f_lo..=top)
                                    .speed(1.0)
                                    .suffix(" Hz"),
                            )
                            .on_hover_text(format!("At most {} Hz", fmt_sig(top as f32)));
                        });
                        ui.end_row();

                        ui.label("Frequency axis");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.log_f, false, "linear");
                            ui.radio_value(&mut self.log_f, true, "log");
                        })
                        .response
                        .on_hover_text(
                            "Wheel over the axis zooms, drag pans, double-click shows all",
                        );
                        ui.end_row();

                        ui.label("Window");
                        let plan = self
                            .job
                            .as_ref()
                            .and_then(|j| j.handle.as_ref())
                            .map(|h| h.plan);
                        egui::ComboBox::from_id_salt(("tfr-window", id))
                            .selected_text(seconds_text(self.window_s))
                            .show_ui(ui, |ui| {
                                for s in WINDOWS_S {
                                    ui.selectable_value(&mut self.window_s, s, seconds_text(s));
                                }
                            })
                            .response
                            .on_hover_text(match plan {
                                Some(p) => format!(
                                    "STFT, Hann window of {} samples = {} s at {} Hz \
                                     (rounded to a power of two)\n\
                                     bins every {} Hz, resolution ≈ {} Hz (−3 dB)",
                                    p.n,
                                    fmt_sig((p.n as f64 / p.rate) as f32),
                                    fmt_sig(p.rate as f32),
                                    fmt_sig(p.df as f32),
                                    fmt_sig((1.44 * p.df) as f32)
                                ),
                                None => "STFT window".into(),
                            });
                        ui.end_row();

                        ui.label("Step");
                        egui::ComboBox::from_id_salt(("tfr-hop", id))
                            .selected_text(seconds_text(self.hop_s))
                            .show_ui(ui, |ui| {
                                for s in HOPS_S {
                                    ui.selectable_value(&mut self.hop_s, s, seconds_text(s));
                                }
                            })
                            .response
                            .on_hover_text("Time between two columns");
                        ui.end_row();

                        ui.label("Averaging");
                        let text = |s: f64| {
                            if s > 0.0 {
                                seconds_text(s)
                            } else {
                                "off".to_string()
                            }
                        };
                        egui::ComboBox::from_id_salt(("tfr-average", id))
                            .selected_text(text(self.average_s))
                            .show_ui(ui, |ui| {
                                for s in AVERAGES_S {
                                    ui.selectable_value(&mut self.average_s, s, text(s));
                                }
                            })
                            .response
                            .on_hover_text(
                                "Each column shows the mean power of the spectra over this \
                                 time: less speckle, but time features blur by this much \
                                 (on top of the window). The columns stay at the middle of \
                                 their time span, so the picture's right edge moves back by \
                                 half of it.",
                            );
                        ui.end_row();

                        ui.label("Colour scale");
                        ui.horizontal(|ui| {
                            let (mut lo, mut hi) =
                                self.db_range.or(self.fitted).unwrap_or((-60.0, 0.0));
                            let a = ui.add(egui::DragValue::new(&mut lo).speed(0.5).suffix(" dB"));
                            ui.label("…");
                            let b = ui.add(egui::DragValue::new(&mut hi).speed(0.5).suffix(" dB"));
                            if a.changed() || b.changed() {
                                self.db_range = Some((lo, hi.max(lo + 1.0)));
                            }
                            if ui
                                .button("Fit")
                                .on_hover_text("Fit the colour scale to the data shown, once")
                                .clicked()
                            {
                                self.db_range = None;
                                self.fitted = None;
                            }
                        });
                        ui.end_row();

                        ui.label("Colormap");
                        egui::ComboBox::from_id_salt(("tfr-colormap", id))
                            .selected_text(self.colormap.map_or("global", Colormap::label))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.colormap, None, "global");
                                for m in [Colormap::Viridis, Colormap::Cividis] {
                                    ui.selectable_value(&mut self.colormap, Some(m), m.label());
                                }
                            });
                        ui.end_row();
                    });
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            n: 16,
            hop: 1,
            factor: 1,
            rate: 100.0,
            bins: 3,
            df: 1.0,
        }
    }

    #[test]
    fn ring_keeps_the_newest_columns_and_marks_them_for_upload() {
        let mut ring = Ring::new(plan());
        let cols = ring.cols as u64;
        assert_eq!(cols, 2_008, "20 s at 10 ms, plus spare columns");
        let fine = Plan {
            hop: 1,
            rate: 1_000.0,
            ..plan()
        };
        assert_eq!(
            Ring::new(fine).cols,
            MAX_COLUMNS,
            "capped at the texture limit"
        );
        ring.add(0, 0, &[1.0, 2.0], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(ring.span(), Some((0, 1)));
        assert_eq!(ring.dirty, Some((0, 2)));
        // Far ahead: the ring only spans its capacity.
        ring.add(0, cols + 5, &[9.0], &[7.0, 8.0, 9.0]);
        assert_eq!(ring.span(), Some((6, cols + 5)));
        assert_eq!(ring.times[5], 9.0);
        assert_eq!(&ring.values[15..18], &[7.0, 8.0, 9.0]);
        // A new epoch starts empty.
        ring.add(1, 0, &[3.0], &[0.0, 0.0, 0.0]);
        assert_eq!(ring.span(), Some((0, 0)));
        assert!(ring.times[5].is_nan());
    }

    #[test]
    fn ring_image_puts_high_frequencies_on_top() {
        let mut ring = Ring::new(plan());
        ring.add(0, 0, &[0.0], &[0.0, 0.5, 1.0]);
        let img = ring.image(0, 1, 0.0, 1.0, Colormap::Viridis);
        assert_eq!(img.resolution(), [1, 3]);
        assert_eq!(img.pixels()[0], Colormap::Viridis.at(1.0));
        assert_eq!(img.pixels()[2], Colormap::Viridis.at(0.0));
    }

    #[test]
    fn dense_bins_are_bucketed_per_pixel() {
        // 1000 bins over 10 pixels: at most 2 points per pixel, with the
        // extremes kept.
        let points = bucketed(
            0..=999,
            |k| k as f32 / 100.0,
            |k| if k == 500 { -5.0 } else { (k % 7) as f32 },
        );
        assert!(points.len() <= 22, "{} points", points.len());
        assert!(points.iter().any(|p| p.y == -5.0));
        assert!(points.iter().any(|p| p.y == 6.0));
        // Sparse bins: one point each.
        assert_eq!(bucketed(0..=9, |k| k as f32 * 10.0, |k| k as f32).len(), 10);
    }

    #[test]
    fn the_low_pass_caps_the_range_of_filtered_tiles_only() {
        let meta = crate::ingest::StreamMeta {
            name: "EEG".into(),
            stream_type: "EEG".into(),
            channels: 4,
            rate: 1_000.0,
            hostname: String::new(),
            source_id: String::new(),
            uid: String::new(),
        };
        let mut slot = Slot::new(0, meta);
        assert_eq!(top_frequency(500.0, Plane::Filtered, &slot, true), 500.0);
        slot.filters.low_pass_hz = Some(40.0);
        assert_eq!(top_frequency(500.0, Plane::Filtered, &slot, true), 40.0);
        assert_eq!(top_frequency(500.0, Plane::Raw, &slot, true), 500.0);
        // Without raw history, "raw" tiles read the filtered plane.
        assert_eq!(top_frequency(500.0, Plane::Raw, &slot, false), 40.0);
        assert_eq!(top_frequency(30.0, Plane::Filtered, &slot, true), 30.0);
    }

    #[test]
    fn sweep_wraps_always_move_forward() {
        // A case where `(⌊a / w⌋ + 1) · w` rounds back onto `a`.
        let (a, w): (f64, f64) = (2_688_876.693_292_652_3, 5.175_873_612_214_491);
        assert!(
            ((a / w).floor() + 1.0) * w <= a,
            "the case still rounds badly"
        );
        assert!(next_wrap(a, w) > a);
        assert_eq!(next_wrap(1.0, 4.0), 4.0);
        assert_eq!(next_wrap(4.0, 4.0), 8.0);
    }

    #[test]
    fn frequency_scales_map_both_ways() {
        let log = FreqScale {
            log: true,
            lo: 1.0,
            hi: 100.0,
        };
        assert!(
            (log.frac(10.0) - 0.5).abs() < 1e-12,
            "a decade is half of two"
        );
        assert!((log.at(0.5) - 10.0).abs() < 1e-9);
        assert_eq!(
            log.ticks(300.0, 30.0),
            vec![1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0]
        );
        let lin = FreqScale {
            log: false,
            lo: 0.0,
            hi: 200.0,
        };
        assert_eq!(lin.frac(50.0), 0.25);
        assert_eq!(lin.ticks(200.0, 50.0), vec![0.0, 50.0, 100.0, 150.0, 200.0]);
        // A narrow log range falls back to round steps.
        let narrow = FreqScale {
            log: true,
            lo: 40.0,
            hi: 60.0,
        };
        assert!(narrow.ticks(200.0, 40.0).len() >= 3);
    }

    #[test]
    fn zooming_keeps_the_pointer_frequency_and_the_limits() {
        // Zoom in ×2 around 100 Hz (the middle) on a linear 0–200 Hz axis.
        let r = zoom_range((0.0, 200.0), false, (0.0, 200.0), 0.5, 0.5, 0.0);
        assert_eq!(r, (50.0, 150.0));
        // Zoom in at the bottom: e.g. to see up to 100 Hz only.
        let r = zoom_range((0.0, 200.0), false, (0.0, 200.0), 0.0, 0.5, 0.0);
        assert_eq!(r, (0.0, 100.0));
        // Zooming out never passes the limits.
        let r = zoom_range((50.0, 150.0), false, (0.0, 200.0), 0.9, 10.0, 0.0);
        assert_eq!(r, (0.0, 200.0));
        // Panning stops at the edge and keeps the width.
        let r = zoom_range((50.0, 150.0), false, (0.0, 200.0), 0.5, 1.0, 1.0);
        assert_eq!(r, (0.0, 100.0));
        // Log axis: zooming around 10 Hz on 1–100 Hz keeps 10 Hz centred.
        let (lo, hi) = zoom_range((1.0, 100.0), true, (1.0, 100.0), 0.5, 0.5, 0.0);
        assert!(((lo * hi).sqrt() - 10.0).abs() < 1e-9);
        assert!((hi / lo - 10.0).abs() < 1e-9);
        // A minimum width.
        let (lo, hi) = zoom_range((50.0, 52.0), false, (0.0, 200.0), 0.5, 0.01, 0.0);
        assert!((hi - lo - 2.0).abs() < 1e-9);
    }

    #[test]
    fn easing_widens_at_once_and_narrows_slowly() {
        let mut r = None;
        ease_range(&mut r, (0.0, 10.0));
        ease_range(&mut r, (-5.0, 5.0));
        let (lo, hi) = r.expect("set");
        assert_eq!(lo, -5.0);
        assert!(hi < 10.0 && hi > 9.0);
    }
}

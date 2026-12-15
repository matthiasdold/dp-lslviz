//! A time-series tile: one stream, stacked channel lanes (UI.md §3.1, §3.4).
//!
//! Traces come from the tile's column cache (`lslviz_render::ColumnCache`),
//! which computes only new columns each frame. They are drawn by the GPU
//! trace renderer (M6) through an egui paint callback: the GPU keeps its own
//! copy of the columns and gets only the new ones. Without it (no suitable
//! GPU, or switched off in the Display panel) the tile builds an egui mesh of
//! thin rectangles every frame, as before M6.
//!
//! The tile never changes app-wide state itself. It returns [`Action`]s and
//! the app applies them after drawing, so a tile only needs to *read* its
//! stream and the shared view settings. (In Rust that also keeps the borrows
//! simple: the tile is borrowed mutably, the slot only for reading.)

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Layout, Mesh, Pos2, Rect, RichText, Sense,
    Shape, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2,
};
use eframe::egui_wgpu;
use std::time::{Duration, Instant};

use lslviz_core::{MarkerLog, Plane};
use lslviz_render::{
    ColumnCache, Lane, LiveWindow, TileDraw, TileTraces, TraceRenderer, View, plot_size_px,
    sweep_shift,
};

use super::colour::{Colormap, ColourMode, channel_colour};
use super::layout::TileId;
use super::streams::{Slot, Status, StreamId};
use super::theme::{ACCENT, BORDER, GRID, HIGHLIGHT, SURFACE, WARN};
use super::{TimeAxis, dropdown};

pub const HEADER_H: f32 = 30.0;
/// Below this lane height, only every n-th label is drawn (UI.md §3.1).
const LABEL_MIN_PX: f32 = 12.0;
const STACK_PX: std::ops::RangeInclusive<f32> = 2.0..=120.0;
/// How often centring re-reads the columns (it reads every column of every
/// visible lane). The shown centres ease towards the result every frame, so
/// nothing jumps.
/// The gain slider spans this factor either way around 1×.
const GAIN_SPAN: f32 = 1_000.0;
/// What the text field accepts (beyond the slider's range).
const GAIN_LIMITS: (f32, f32) = (1e-6, 1e6);
/// Width of the gain slider in the tile header (points).
const GAIN_SLIDER_W: f32 = 160.0;
const STATS_EVERY: Duration = Duration::from_millis(250);

/// How lanes fill the tile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stack {
    /// All visible channels in the tile height.
    Fit,
    /// Fixed lane height in points; the tile scrolls.
    Px(f32),
}

/// A marker stream as the tiles draw it.
pub struct MarkerView<'a> {
    pub log: &'a MarkerLog,
    pub name: &'a str,
    pub colour: Color32,
    /// Label row at the top of the plot (one per shown marker stream).
    pub row: usize,
}

/// A PSD tile, as the channel menu offers it ("Add Ch05 to PSD…").
pub struct PsdTarget {
    pub id: TileId,
    pub stream: StreamId,
    pub channels: Vec<usize>,
}

/// Settings shared by all tiles for one frame.
pub struct DrawCtx<'a> {
    /// PSD tiles that channels can be added to.
    pub psd_targets: &'a [PsdTarget],
    /// The spectral thread, for PSD and TFR tiles (`None`: not running).
    pub spectral: Option<&'a crate::spectral::Spectral>,
    /// Shown marker streams (U4: every tile shows all of them).
    pub markers: &'a [MarkerView<'a>],
    pub time: &'a TimeAxis,
    pub colour: ColourMode,
    pub colormap: Colormap,
    pub dark: bool,
    pub selected: Option<(StreamId, usize)>,
    /// Minimum trace thickness in physical pixels.
    pub line_px: f32,
    pub axis_labels: bool,
    /// A tile is being dragged: no hover read-outs.
    pub moving: bool,
    /// Streams keep a raw plane (`--raw-history` > 0), so tiles may show it.
    pub raw_history: bool,
    /// The GPU trace renderer; `None`: draw egui meshes.
    pub renderer: Option<&'a TraceRenderer>,
}

/// What the user asked for in a tile this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Close,
    /// Dragging the header started: move the tile.
    StartMove,
    /// The tile was clicked: "selected tile" for placing new tiles.
    Focus,
    /// Toggle the linked channel selection.
    Select(usize),
    Hide(usize),
    /// Exclude the channel from CAR, or include it again.
    ToggleCar(usize),
    ShowAll,
    /// Open the Streams panel on this tile's stream.
    OpenChannels,
    /// Pan by this many seconds (positive: back in time). Freezes.
    Pan(f64),
    /// Multiply the window by this factor.
    Zoom(f64),
    /// A new PSD tile of this channel.
    Psd(usize),
    /// A new TFR tile of this channel.
    Tfr(usize),
    /// Add a channel (second) to a PSD tile (first).
    AddToPsd(TileId, usize),
}

pub struct TimeSeriesTile {
    pub stream: StreamId,
    /// Which plane of the stream's history the tile shows. Switching is
    /// free: the tile just reads the other plane.
    pub input: Plane,
    pub stack: Stack,
    /// Amplitude = `base` × `gain` points per signal unit.
    ///
    /// `base` is fitted to the data once (NaN until the first data; again
    /// on "auto") so that a typical channel fills its lane at gain 1. It
    /// is in points per unit, not per lane: changing the channel spacing
    /// (offset slider) or the tile size leaves the amplitude alone. It
    /// never follows the data by itself, so traces don't change size.
    base: f32,
    /// The user's multiplication factor (slider, text field, `+` / `-`,
    /// Ctrl + wheel over the channel labels).
    pub gain: f32,
    /// The gain field's text while it is being edited, and whether the
    /// last entry was invalid.
    gain_text: String,
    gain_invalid: bool,
    /// The first fit sees only the first moments of data: it is refined
    /// once, at this time, and never again by itself.
    refine_at: Option<Instant>,
    fitted_once: bool,
    pub scale_bar: bool,
    /// Overrides the global colour mode (UI.md §3.5).
    pub colour: Option<ColourMode>,
    pub settings_open: bool,
    /// The pointer is over the body (for `+` / `-`).
    pub hovered: bool,
    // Per-frame state, kept so drawing doesn't allocate.
    /// Per channel: the value drawn on the lane's middle line (eased) and
    /// its target. NaN until first computed.
    center: Vec<f32>,
    center_target: Vec<f32>,
    /// When the statistics were last computed.
    stats_at: Option<Instant>,
    scroll_px: f32,
    last_lane_h: f32,
    menu_channel: Option<usize>,
    /// Min/max columns of the window, all channels; kept between frames.
    cache: ColumnCache,
    /// The GPU copy of `cache` (while the GPU renderer is in use).
    gpu: Option<TileTraces>,
    /// This frame's lanes as the renderer gets them (kept to avoid
    /// allocating).
    lane_buf: Vec<Lane>,
    lanes: Vec<usize>,
    /// Sweep mode: the shift used last frame, with the column count and
    /// samples per column it was for (see `sweep_shift`).
    sweep: Option<(usize, usize, f64)>,
}

impl TimeSeriesTile {
    pub fn new(stream: StreamId) -> TimeSeriesTile {
        TimeSeriesTile {
            stream,
            input: Plane::Filtered,
            stack: Stack::Fit,
            base: f32::NAN,
            gain: 1.0,
            gain_text: "1".into(),
            gain_invalid: false,
            refine_at: None,
            fitted_once: false,
            scale_bar: false,
            colour: None,
            settings_open: false,
            hovered: false,
            center: Vec::new(),
            center_target: Vec::new(),
            stats_at: None,
            scroll_px: 0.0,
            last_lane_h: 20.0,
            menu_channel: None,
            cache: ColumnCache::default(),
            gpu: None,
            lane_buf: Vec::new(),
            lanes: Vec::new(),
            sweep: None,
        }
    }

    /// `+` / `-`, Ctrl + wheel: multiplies the gain by `factor`.
    pub fn change_gain(&mut self, factor: f32) {
        self.set_gain(self.gain * factor);
    }

    fn set_gain(&mut self, gain: f32) {
        if gain.is_finite() {
            self.gain = gain.clamp(GAIN_LIMITS.0, GAIN_LIMITS.1);
            self.refine_at = None; // the user's choice wins
        }
    }

    /// The fitted amplitude (points per signal unit; `None` before the
    /// first fit) and the gain factor, for saving.
    pub fn amplitude(&self) -> (Option<f32>, f32) {
        (self.base.is_finite().then_some(self.base), self.gain)
    }

    /// Restores a saved amplitude: the fitted base (fitted afresh if
    /// `None`) and the gain factor.
    pub fn restore_amplitude(&mut self, base: Option<f32>, gain: f32) {
        if let Some(b) = base.filter(|b| b.is_finite() && *b > 0.0) {
            self.base = b;
            self.fitted_once = true; // no refinement: the saved fit wins
        }
        self.set_gain(gain);
        self.gain_text = fmt_sig(self.gain);
    }

    /// Fits the amplitude to the data once more (at the next frame), at
    /// gain 1.
    fn refit_gain(&mut self) {
        self.base = f32::NAN;
        self.gain = 1.0;
    }

    /// Points per signal unit (1 until the first fit).
    fn points_per_unit(&self) -> f32 {
        valid_scale(self.base) * self.gain
    }

    /// Gain: "auto", a logarithmic slider and a free text field for the
    /// factor (in a right-to-left layout, so added from the right).
    fn gain_controls(&mut self, ui: &mut Ui, id: TileId) {
        ui.label("×");
        let field_id = egui::Id::unique(("gain-field", id));
        let editing = ui.memory(|m| m.has_focus(field_id));
        if !editing {
            self.gain_text = fmt_sig(self.gain);
        }
        let mut field = egui::TextEdit::singleline(&mut self.gain_text)
            .id(field_id)
            .desired_width(44.0);
        if self.gain_invalid {
            field = field.text_color(ui.visuals().error_fg_color);
        }
        let r = ui.add(field).on_hover_text(if self.gain_invalid {
            "Not a positive number: the gain stays as it was"
        } else {
            "Gain factor: type any number (Enter applies)"
        });
        if r.lost_focus() {
            match parse_factor(&self.gain_text) {
                Some(g) => {
                    self.gain_invalid = false;
                    self.set_gain(g);
                }
                None => self.gain_invalid = true,
            }
        }
        ui.scope(|ui| {
            ui.spacing_mut().slider_width = GAIN_SLIDER_W;
            let mut g = self.gain;
            if ui
                .add(
                    egui::Slider::new(&mut g, 1.0 / GAIN_SPAN..=GAIN_SPAN)
                        .logarithmic(true)
                        .show_value(false),
                )
                .on_hover_text(
                    "Gain: multiplies the amplitude (Ctrl + wheel over the channel names)",
                )
                .changed()
            {
                self.set_gain(g);
                self.gain_invalid = false;
            }
        });
        if ui
            .small_button("auto")
            .on_hover_text(
                "Fit the amplitude to the data shown now, at gain 1 (once; it stays fixed)",
            )
            .clicked()
        {
            self.refit_gain();
        }
        ui.weak("Gain");
    }

    /// Draws the tile into `rect` and returns what the user asked for.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        rect: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        ui.painter().rect(
            rect,
            6.0,
            SURFACE.get(cx.dark),
            Stroke::new(1.0, BORDER.get(cx.dark)),
            StrokeKind::Inside,
        );
        let header = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + HEADER_H));
        let gear = self.header(ui, id, header, slot, cx, &mut actions);
        ui.painter().hline(
            rect.x_range().shrink(1.0),
            header.bottom(),
            Stroke::new(1.0, BORDER.get(cx.dark)),
        );
        let body = Rect::from_min_max(pos2(rect.left(), header.bottom()), rect.max).shrink(4.0);
        self.body(ui, id, body, slot, cx, &mut actions);
        if self.settings_open {
            self.settings_open = self.settings(ui.ctx(), id, gear, cx, &mut actions);
        }
        actions
    }

    /// Title, controls, ✕. Returns the ⚙ button's rectangle.
    fn header(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        header: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
        actions: &mut Vec<Action>,
    ) -> Rect {
        // The header background is the drag handle for moving the tile.
        // It is created before the widgets, so the widgets (created later)
        // win when the pointer is over them.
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

        let m = &slot.meta;
        let mut gear = header;
        let mut hui = ui.new_child(
            UiBuilder::new()
                .id_salt(("tile-header", id))
                .max_rect(header.shrink2(vec2(10.0, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        hui.label(RichText::new(&m.name).strong());
        let showing = if self.stack == Stack::Fit {
            slot.visible().len()
        } else {
            self.lanes.len()
        };
        hui.label(
            RichText::new(format!(
                "{} ch · {} · showing {}",
                m.channels,
                rate_text(m.rate),
                showing
            ))
            .monospace()
            .weak(),
        );
        match slot.status() {
            Status::Live => {}
            Status::Lost => {
                hui.colored_label(WARN.get(cx.dark), "◌ lost: reconnecting");
            }
            Status::Waiting => {
                hui.colored_label(WARN.get(cx.dark), "◌ waiting");
            }
        }
        if self.input == Plane::Raw && cx.raw_history {
            hui.colored_label(ACCENT.get(cx.dark), "raw")
                .on_hover_text("This tile shows unfiltered data (tile settings ≡ → Input)");
        } else if !slot.filters.is_identity() {
            // What the shown data went through (the Filters panel's setting).
            hui.label(RichText::new(slot.filters.to_string()).monospace().weak())
                .on_hover_text("Filters of this stream (Filters panel)");
        }
        if slot.refiltering() {
            hui.colored_label(WARN.get(cx.dark), "re-filtering…")
                .on_hover_text("A filter change is being applied to the history");
        }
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
                .add(egui::Button::selectable(self.settings_open, "≡").frame(false))
                .on_hover_text("Tile settings");
            if g.clicked() {
                self.settings_open = !self.settings_open;
            }
            gear = g.rect;
            // Right-to-left layout: the widgets appear in reverse order.
            self.gain_controls(ui, id);
            let mut px = self.last_lane_h.clamp(*STACK_PX.start(), *STACK_PX.end());
            if ui
                .add(
                    egui::Slider::new(&mut px, STACK_PX)
                        .logarithmic(true)
                        .show_value(false),
                )
                .on_hover_text(
                    "Spacing between channels (Shift + wheel); the amplitude stays. \
                     Fit all channels into the tile: ≡ menu",
                )
                .changed()
            {
                self.stack = Stack::Px(px);
            }
            ui.weak("Offset");
        });
        gear
    }

    /// The lanes: traces, labels, time axis, interaction.
    fn body(
        &mut self,
        ui: &mut Ui,
        id: TileId,
        body: Rect,
        slot: &Slot,
        cx: &DrawCtx<'_>,
        actions: &mut Vec<Action>,
    ) {
        self.hovered = false;
        let weak = ui.visuals().weak_text_color();
        let Some(sub) = &slot.sub else {
            let m = &slot.meta;
            let mut text = format!("Waiting for {} ({})…", m.name, m.stream_type);
            if let Some(e) = &slot.error {
                text.push_str("\n\n");
                text.push_str(e);
            }
            ui.painter().text(
                body.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(13.0),
                weak,
            );
            return;
        };
        let visible = slot.visible();
        if visible.is_empty() {
            let mut cui = ui.new_child(
                UiBuilder::new()
                    .id_salt(("tile-empty", id))
                    .max_rect(body)
                    .layout(Layout::top_down(Align::Center)),
            );
            cui.add_space(body.height() / 2.0 - 20.0);
            cui.weak("All channels of this stream are hidden.");
            if cui.button("Show all").clicked() {
                actions.push(Action::ShowAll);
            }
            return;
        }

        // Geometry.
        let longest = visible
            .iter()
            .map(|&ch| slot.labels[ch].chars().count())
            .max()
            .unwrap_or(4);
        let label_w = (longest as f32 * 6.6 + 12.0).clamp(36.0, 110.0);
        let axis_h = if cx.axis_labels { 16.0 } else { 0.0 };
        let plot = Rect::from_min_max(body.min + vec2(label_w, 0.0), body.max - vec2(0.0, axis_h));
        if plot.width() < 4.0 || plot.height() < 4.0 {
            return;
        }
        let n_vis = visible.len();
        let lane_h = match self.stack {
            Stack::Fit => plot.height() / n_vis as f32,
            Stack::Px(p) => p,
        }
        .max(0.5);
        self.last_lane_h = lane_h;
        let total = lane_h * n_vis as f32;
        let max_scroll = (total - plot.height()).max(0.0);
        self.scroll_px = self.scroll_px.clamp(0.0, max_scroll);
        let first = (self.scroll_px / lane_h).floor() as usize;
        let last = (((self.scroll_px + plot.height()) / lane_h).ceil() as usize).min(n_vis);
        self.lanes.clear();
        self.lanes.extend_from_slice(&visible[first..last]);
        // This frame's scroll offset (a copy: the wheel below changes
        // `self.scroll_px` for the next frame while the closures use this).
        let scrolled = self.scroll_px;
        let lane_top = |lane: usize| plot.top() + lane as f32 * lane_h - scrolled;

        // Columns: one per physical pixel, but never fewer than one sample
        // per column, so the time span stays exactly the window (linked
        // axes, U3) even when a slow stream is zoomed in.
        let rate = sub.meta.rate;
        let ppp = ui.ctx().pixels_per_point();
        let t = cx.time;
        let cols = ((plot.width() * ppp).floor() as usize)
            .min((t.window_s * rate).floor() as usize)
            .min(cx.renderer.map_or(usize::MAX, TraceRenderer::max_columns))
            .max(2);
        let col_w = plot.width() / cols as f32;
        // The plane this tile shows. Sample indices are the same in both
        // planes, so the window applies to either.
        let store = sub.store.plane(self.input);
        let written = store.written();
        let window_n = (t.window_s * rate) as u64;
        // The shared end time as a sample index of this stream (U3). A
        // stream that lags behind (bigger chunks, more latency) shows its
        // not-yet-arrived part as an empty strip at the right edge.
        let mut end = t
            .end_t
            .and_then(|te| sub.time.index_at(te))
            .map_or(written, |i| i.max(0.0).floor() as u64)
            .min(written + window_n);
        if t.frozen {
            // Once the frozen span starts to drop out of the history,
            // follow the oldest data instead of showing an emptying tile.
            end = end.max(store.readable().start + window_n).min(written);
        }
        let win = LiveWindow::new(end, rate, t.window_s, cols);
        // Only the columns that are new since the last frame are queried.
        self.cache.update(store, &win);
        self.update_scales();

        // Interaction.
        let response = ui.interact(
            body,
            egui::Id::unique(("tile-body", id)),
            Sense::click_and_drag(),
        );
        let hover = response.hover_pos().filter(|_| !cx.moving);
        let lane_at = |y: f32| {
            let lane = ((y - plot.top() + scrolled) / lane_h).floor();
            (lane >= 0.0 && (lane as usize) < n_vis).then_some(lane as usize)
        };
        if response.clicked()
            && let Some(lane) = response.interact_pointer_pos().and_then(|p| lane_at(p.y))
        {
            actions.push(Action::Select(visible[lane]));
            actions.push(Action::Focus);
        }
        if response.secondary_clicked() {
            self.menu_channel = response
                .interact_pointer_pos()
                .and_then(|p| lane_at(p.y))
                .map(|lane| visible[lane]);
        }
        if response.dragged() && response.drag_delta().x != 0.0 {
            actions.push(Action::Pan(
                f64::from(response.drag_delta().x / plot.width()) * t.window_s,
            ));
        }
        if response.hovered() {
            self.hovered = true;
            let (scroll, zoom, shift) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift));
            // Over the channel names (the Y axis), Ctrl + wheel is the gain;
            // over the traces, the time window. (egui reports Ctrl + wheel
            // as a zoom factor.)
            let on_y_axis = hover.is_some_and(|p| p.x < plot.left());
            if on_y_axis {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if zoom != 1.0 && on_y_axis {
                self.change_gain(zoom);
            } else if zoom != 1.0 {
                actions.push(Action::Zoom(f64::from(1.0 / zoom)));
            } else if shift {
                // egui turns Shift + wheel into horizontal scrolling.
                let d = scroll.x + scroll.y;
                if d != 0.0 {
                    let px = (lane_h * (1.0 + d / 200.0)).clamp(*STACK_PX.start(), *STACK_PX.end());
                    self.stack = Stack::Px(px);
                }
            } else {
                self.scroll_px = (self.scroll_px - scroll.y).clamp(0.0, max_scroll);
                if scroll.x != 0.0 {
                    actions.push(Action::Pan(f64::from(scroll.x / plot.width()) * t.window_s));
                }
            }
        }

        // Painting.
        let grid = GRID.get(cx.dark);
        let painter = ui.painter_at(body);
        let traces_painter = ui.painter_at(plot);
        let seconds = win.seconds(rate);
        let step = nice_step(seconds, f64::from(plot.width()) / 90.0);
        let mut tick = 0.0;
        while tick <= seconds + 1e-9 {
            let frac = (tick / seconds) as f32;
            let x = if t.sweep {
                plot.left() + frac * plot.width()
            } else {
                plot.right() - frac * plot.width()
            };
            painter.vline(x, plot.y_range(), Stroke::new(1.0, grid));
            if cx.axis_labels {
                let text = if t.sweep {
                    format_seconds(tick, step)
                } else if tick == 0.0 && !t.frozen {
                    "now".to_string()
                } else {
                    format!("−{}", format_seconds(tick + t.pan_s, step))
                };
                let align = if frac < 0.02 {
                    Align2::RIGHT_TOP
                } else if frac > 0.98 {
                    Align2::LEFT_TOP
                } else {
                    Align2::CENTER_TOP
                };
                let align = if t.sweep { mirror(align) } else { align };
                painter.text(
                    pos2(x, plot.bottom() + 2.0),
                    align,
                    text,
                    FontId::monospace(10.5),
                    weak,
                );
            }
            tick += step;
        }

        // Traces: the selected channel last, so it is drawn on top.
        let selected = cx
            .selected
            .filter(|(s, _)| *s == slot.id)
            .and_then(|(_, ch)| self.lanes.iter().position(|&c| c == ch));
        let mode = self.colour.unwrap_or(cx.colour);
        let gap = if t.sweep { (cols / 100).max(2) } else { 0 };
        let order = (0..self.lanes.len())
            .filter(|&i| Some(i) != selected)
            .chain(selected);
        // Each lane as the renderer gets it, in physical pixels relative to
        // the plot's top-left corner.
        self.lane_buf.clear();
        for i in order {
            let ch = self.lanes[i];
            let is_sel = Some(i) == selected;
            let colour = if is_sel {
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
            };
            let lane = Lane {
                row: ch as u32,
                y_mid: (lane_top(first + i) + lane_h / 2.0 - plot.top()) * ppp,
                ppu: self.points_per_unit() * ppp,
                center: self.center[ch],
                thick: if is_sel {
                    cx.line_px.max(2.0)
                } else {
                    cx.line_px
                },
                colour: colour.to_array(),
            };
            self.lane_buf.push(lane);
        }
        // Sweep mode: align this tile's sweep line in time with the others,
        // from the stream's time at sample 0 (constant but for jitter).
        let n_ref = (win.first as f64 * win.spc).round() as u64;
        let shift = match sub.time.time_at(n_ref) {
            Some(t_ref) if t.sweep => {
                let col_s = win.spc / rate;
                let offset = (t_ref - n_ref as f64 / rate) / col_s;
                let prev = self
                    .sweep
                    .filter(|&(_, count, spc)| count == cols && spc == win.spc)
                    .map(|(s, _, _)| s);
                let s = sweep_shift(offset, cols, prev);
                self.sweep = Some((s, cols, win.spc));
                s
            }
            _ => 0,
        };
        let view = View {
            size_px: plot_size_px([plot.min.x, plot.min.y], [plot.max.x, plot.max.y], ppp),
            sweep: t.sweep,
            gap,
            lines: win.lines(),
            shift,
        };
        match cx.renderer {
            Some(r) if self.cache.channels() <= r.max_channels() => {
                // `get_or_insert_with`: create the GPU side on first use.
                let gpu = self.gpu.get_or_insert_with(|| TileTraces::new(r));
                gpu.sync(r, &self.cache);
                gpu.set_view(r, &self.cache, &view, &self.lane_buf);
                if let Some(draw) = gpu.draw_call(r) {
                    traces_painter.add(egui_wgpu::Callback::new_paint_callback(
                        plot,
                        TraceCallback(draw),
                    ));
                }
            }
            _ => {
                // Dropping the GPU side means a full upload if it comes back.
                self.gpu = None;
                traces_painter.add(self.mesh(&plot, ppp, col_w, &win, &view));
            }
        }
        if t.sweep {
            let newest = ((win.first + cols as u64 - 1 + shift as u64) % cols as u64) as f32 + 1.0;
            traces_painter.vline(
                plot.left() + newest * col_w,
                plot.y_range(),
                Stroke::new(1.0, ACCENT.get(cx.dark)),
            );
        }

        // Markers (M7): a line per event through all lanes, the labels in one
        // row per marker stream at the top. Positions come from time, so
        // markers line up across tiles and with the traces.
        let mut near_markers = Vec::new();
        let right_n = ((win.first + cols as u64) as f64 * win.spc) as u64;
        if !cx.markers.is_empty()
            && let Some(right_t) = sub.time.time_at(right_n)
        {
            let seconds = win.seconds(rate);
            // Sweep mode: nothing in the gap in front of the sweep line.
            let hidden_s = gap as f64 * seconds / cols as f64;
            let x_of = |tm: f64| {
                let frac = if t.sweep {
                    (tm / seconds).rem_euclid(1.0)
                } else {
                    1.0 - (right_t - tm) / seconds
                };
                plot.left() + frac as f32 * plot.width()
            };
            let font = FontId::monospace(10.5);
            let backdrop = SURFACE.get(cx.dark).gamma_multiply(0.85);
            for m in cx.markers {
                let y = plot.top() + 2.0 + m.row as f32 * 14.0;
                let mut taken: Vec<Rect> = Vec::new();
                m.log
                    .for_each_in(right_t - seconds + hidden_s..right_t, |tm, label| {
                        let x = x_of(tm);
                        traces_painter.vline(x, plot.y_range(), Stroke::new(1.0, m.colour));
                        if hover.is_some_and(|p| plot.contains(p) && (p.x - x).abs() <= 4.0) {
                            near_markers.push(format!(
                                "{}: {label}   −{:.3} s",
                                m.name,
                                right_t - tm
                            ));
                        }
                        // A label that would overlap one already drawn in its
                        // row is left out (newest first); the line stays.
                        let galley = traces_painter.layout_no_wrap(
                            label.to_string(),
                            font.clone(),
                            m.colour,
                        );
                        let rect = Rect::from_min_size(pos2(x + 3.0, y), galley.size()).expand(1.0);
                        if taken.iter().all(|r| !r.expand(2.0).intersects(rect)) {
                            traces_painter.rect_filled(rect, 2.0, backdrop);
                            traces_painter.galley(rect.min + vec2(1.0, 1.0), galley, m.colour);
                            taken.push(rect);
                        }
                    });
            }
        }

        // Labels: every n-th when lanes are thin.
        let every = (LABEL_MIN_PX / lane_h).ceil().max(1.0) as usize;
        let label_painter = ui.painter_at(Rect::from_x_y_ranges(body.x_range(), plot.y_range()));
        for (i, &ch) in self.lanes.iter().enumerate() {
            let lane = first + i;
            let is_sel = Some(i) == selected;
            if !lane.is_multiple_of(every) && !is_sel {
                continue;
            }
            let (colour, font) = if is_sel {
                (HIGHLIGHT.get(cx.dark), FontId::monospace(11.5))
            } else {
                (weak, FontId::monospace(11.0))
            };
            label_painter.text(
                pos2(body.left() + 2.0, lane_top(lane) + lane_h / 2.0),
                Align2::LEFT_CENTER,
                &slot.labels[ch],
                font,
                colour,
            );
        }

        // Scroll position, when lanes don't fit.
        if max_scroll > 0.0 {
            let h = plot.height() * plot.height() / total;
            let y = plot.top() + (plot.height() - h) * scrolled / max_scroll;
            painter.rect_filled(
                Rect::from_min_size(pos2(plot.right() - 3.0, y), vec2(3.0, h)),
                1.5,
                BORDER.get(cx.dark),
            );
        }

        if self.scale_bar {
            let x = plot.right() - 10.0;
            let y = plot.bottom() - 4.0;
            painter.vline(
                x,
                y - lane_h.min(plot.height() - 8.0)..=y,
                Stroke::new(2.0, weak),
            );
            painter.text(
                pos2(x - 4.0, y),
                Align2::RIGHT_BOTTOM,
                format!("{} /lane", fmt_sig(lane_h / self.points_per_unit())),
                FontId::monospace(10.5),
                weak,
            );
        }

        // Hover read-out: channel, time, value range at the cursor.
        if let Some(p) = hover
            && plot.contains(p)
            && let Some(lane) = lane_at(p.y)
        {
            painter.vline(
                p.x,
                plot.y_range(),
                Stroke::new(1.0, weak.gamma_multiply(0.5)),
            );
            let ch = visible[lane];
            let slot_k = (((p.x - plot.left()) / col_w).floor() as usize).min(cols - 1);
            let k = if t.sweep {
                (slot_k + cols - ((win.first + shift as u64) % cols as u64) as usize) % cols
            } else {
                slot_k
            };
            let ago = (cols - k) as f64 * win.spc / rate + if t.frozen { t.pan_s } else { 0.0 };
            let value = Some(self.cache.span(ch, k)).filter(|s| !s[0].is_nan());
            let label = slot.labels[ch].clone();
            let mut text = match value {
                Some([lo, hi]) if lo == hi => format!("{label}   −{ago:.3} s\n{}", fmt_sig(lo)),
                Some([lo, hi]) => {
                    format!("{label}   −{ago:.3} s\n{} … {}", fmt_sig(lo), fmt_sig(hi))
                }
                None => format!("{label}   −{ago:.3} s\nno data"),
            };
            for m in &near_markers {
                text.push('\n');
                text.push_str(m);
            }
            response.clone().on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(text).monospace());
            });
        }

        // Right-click menu on a channel (UI.md §3.3, §3.7).
        if let Some(ch) = self.menu_channel {
            let label = &slot.labels[ch];
            response.context_menu(|ui| {
                ui.label(RichText::new(label).strong());
                ui.separator();
                if ui.button(format!("PSD of {label}")).clicked() {
                    actions.push(Action::Psd(ch));
                }
                let targets: Vec<&PsdTarget> = cx
                    .psd_targets
                    .iter()
                    .filter(|t| t.stream == slot.id && !t.channels.contains(&ch))
                    .collect();
                ui.add_enabled_ui(!targets.is_empty(), |ui| {
                    ui.menu_button(format!("Add {label} to PSD…"), |ui| {
                        for t in &targets {
                            let names: Vec<&str> = t
                                .channels
                                .iter()
                                .take(4)
                                .map(|&c| slot.labels[c].as_str())
                                .collect();
                            let more = if t.channels.len() > 4 { ", …" } else { "" };
                            if ui
                                .button(format!("PSD of {}{more}", names.join(", ")))
                                .clicked()
                            {
                                actions.push(Action::AddToPsd(t.id, ch));
                            }
                        }
                    });
                })
                .response
                .on_disabled_hover_text("No PSD tile of this stream without this channel");
                if ui.button(format!("TFR of {label}")).clicked() {
                    actions.push(Action::Tfr(ch));
                }
                ui.separator();
                if ui.button(format!("Select {label}")).clicked() {
                    actions.push(Action::Select(ch));
                }
                if ui.button(format!("Hide {label}")).clicked() {
                    actions.push(Action::Hide(ch));
                }
                let excluded = slot.filter_ui.car_exclude.contains(&ch);
                let text = if excluded {
                    "Include in CAR"
                } else {
                    "Exclude from CAR"
                };
                if ui
                    .button(text)
                    .on_hover_text("A bad channel spoils the common average of all others")
                    .clicked()
                {
                    actions.push(Action::ToggleCar(ch));
                }
                ui.separator();
                if ui.button("Show / hide channels…").clicked() {
                    actions.push(Action::OpenChannels);
                }
            });
        }
    }

    /// The traces as one egui mesh of thin rectangles (line mode: line
    /// segments): the CPU fallback, and the renderer before M6. Rebuilt every
    /// frame, so it costs far more than the GPU path; same picture.
    fn mesh(&self, plot: &Rect, ppp: f32, col_w: f32, win: &LiveWindow, view: &View) -> Shape {
        let cols = win.count;
        if view.lines {
            return self.polylines(plot, ppp, col_w, win, view);
        }
        let mut mesh = Mesh::default();
        mesh.reserve_vertices(4 * cols * self.lane_buf.len());
        mesh.reserve_triangles(2 * cols * self.lane_buf.len());
        for lane in &self.lane_buf {
            let ch = lane.row as usize;
            let [r, g, b, a] = lane.colour;
            let colour = Color32::from_rgba_premultiplied(r, g, b, a);
            // Back from physical pixels to egui points.
            let base = plot.top() + lane.y_mid / ppp;
            let ppu = lane.ppu / ppp;
            let thick = lane.thick / ppp;
            for k in view.gap..cols {
                let s = self.cache.span(ch, k);
                if s[0].is_nan() {
                    continue;
                }
                let slot_k = if view.sweep {
                    ((win.first + k as u64 + view.shift as u64) % cols as u64) as usize
                } else {
                    k
                };
                let x = plot.left() + slot_k as f32 * col_w;
                let top = (base - (s[1] - lane.center) * ppu).clamp(plot.top(), plot.bottom());
                let bottom = (base - (s[0] - lane.center) * ppu)
                    .clamp(plot.top(), plot.bottom())
                    .max(top + thick);
                mesh.add_colored_rect(
                    Rect::from_min_max(
                        Pos2::new(x, top),
                        Pos2::new(x + col_w.max(1.0 / ppp), bottom),
                    ),
                    colour,
                );
            }
        }
        Shape::mesh(mesh)
    }

    /// Line mode for the CPU fallback: one polyline per lane and run of
    /// samples (broken at gaps, and in sweep mode at the sweep line).
    fn polylines(&self, plot: &Rect, ppp: f32, col_w: f32, win: &LiveWindow, view: &View) -> Shape {
        let cols = win.count;
        let mut shapes = Vec::new();
        let mut points = Vec::new();
        for lane in &self.lane_buf {
            let [r, g, b, a] = lane.colour;
            let stroke = Stroke::new(
                lane.thick / ppp,
                Color32::from_rgba_premultiplied(r, g, b, a),
            );
            let base = plot.top() + lane.y_mid / ppp;
            let ppu = lane.ppu / ppp;
            let mut flush = |points: &mut Vec<Pos2>| {
                if points.len() >= 2 {
                    shapes.push(Shape::line(std::mem::take(points), stroke));
                }
                points.clear();
            };
            for k in view.gap..cols {
                let s = self.cache.span(lane.row as usize, k);
                let slot_k = if view.sweep {
                    ((win.first + k as u64 + view.shift as u64) % cols as u64) as usize
                } else {
                    k
                };
                // Sweep mode wraps at the right edge: start a new line.
                if s[0].is_nan() || (view.sweep && slot_k == 0) {
                    flush(&mut points);
                }
                if !s[0].is_nan() {
                    let x = plot.left() + (slot_k as f32 + 0.5) * col_w;
                    points.push(pos2(x, base - (s[0] - lane.center) * ppu));
                }
            }
            flush(&mut points);
        }
        Shape::Vec(shapes)
    }

    /// The one-time gain fit, and centring: new centres from the column
    /// cache every [`STATS_EVERY`], eased towards every frame so traces don't
    /// jump.
    fn update_scales(&mut self) {
        let n = self.cache.channels();
        for v in [&mut self.center, &mut self.center_target] {
            if v.len() != n {
                v.clear();
                v.resize(n, f32::NAN);
            }
        }
        let now = Instant::now();
        if self.stats_at.is_none_or(|t| now - t >= STATS_EVERY) {
            self.stats_at = Some(now);
            for &ch in &self.lanes {
                self.center_target[ch] = self.cache.center(ch);
            }
        }
        // The gain is fitted once (first data, or "auto"), never tracked.
        let refine = self.refine_at.is_some_and(|t| now >= t);
        if (!self.base.is_finite() || refine)
            && let Some(r) = self.cache.typical_range(&self.lanes)
            && r > 0.0
        {
            // The very first fit is refined once, 2 s later; "auto" isn't.
            self.refine_at = if refine || self.fitted_once {
                None
            } else {
                Some(now + Duration::from_secs(2))
            };
            self.fitted_once = true;
            // A typical channel's range fills two thirds of its lane.
            self.base = self.last_lane_h / (r * 1.5);
        }
        for &ch in &self.lanes {
            // A lane that just scrolled into view gets its centre at once.
            if self.center_target[ch].is_nan() {
                self.center_target[ch] = self.cache.center(ch);
            }
            ease(&mut self.center[ch], self.center_target[ch]);
        }
    }

    /// The ⚙ drop-down. Returns whether it stays open.
    fn settings(
        &mut self,
        ctx: &egui::Context,
        id: TileId,
        anchor: Rect,
        cx: &DrawCtx<'_>,
        actions: &mut Vec<Action>,
    ) -> bool {
        dropdown(
            ctx,
            egui::Id::unique(("tile-settings", id)),
            anchor,
            true,
            |ui| {
                ui.set_width(250.0);
                ui.strong("Time series");
                ui.add_space(4.0);
                egui::Grid::new(("tile-settings-grid", id))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Input");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.input, Plane::Filtered, "filtered");
                            ui.add_enabled_ui(cx.raw_history, |ui| {
                                ui.radio_value(&mut self.input, Plane::Raw, "raw");
                            })
                            .response
                            .on_disabled_hover_text(
                                "No raw history kept (started with --raw-history 0)",
                            );
                        })
                        .response
                        .on_hover_text(
                            "Both cover the whole history; switching recomputes nothing. \
                             No filters yet, so both show the same data for now.",
                        );
                        ui.end_row();

                        ui.label("Channel offset");
                        ui.horizontal(|ui| {
                            if ui.radio(self.stack == Stack::Fit, "fit").clicked() {
                                self.stack = Stack::Fit;
                            }
                            let mut px = self.last_lane_h;
                            if ui.radio(matches!(self.stack, Stack::Px(_)), "").clicked() {
                                self.stack = Stack::Px(px);
                            }
                            if ui
                                .add(
                                    egui::DragValue::new(&mut px)
                                        .range(STACK_PX)
                                        .suffix(" px")
                                        .max_decimals(0),
                                )
                                .changed()
                            {
                                self.stack = Stack::Px(px);
                            }
                        });
                        ui.end_row();

                        ui.label("Gain");
                        ui.horizontal(|ui| {
                            ui.label(format!("{}× (fixed)", fmt_sig(self.gain)));
                            if ui.button("Fit to data").clicked() {
                                self.refit_gain();
                            }
                        });
                        ui.end_row();

                        ui.label("Scale bar");
                        ui.checkbox(&mut self.scale_bar, "");
                        ui.end_row();

                        ui.label("Colour");
                        egui::ComboBox::from_id_salt(("tile-colour", id))
                            .selected_text(self.colour.map_or("global", ColourMode::label))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.colour, None, "global");
                                for m in ColourMode::ALL {
                                    ui.selectable_value(&mut self.colour, Some(m), m.label());
                                }
                            });
                        ui.end_row();
                    });
                ui.add_space(4.0);
                if ui.button("Show / hide channels…").clicked() {
                    actions.push(Action::OpenChannels);
                }
            },
        )
    }
}

/// egui's hook into its own render pass: draws one tile's traces there.
/// egui calls `paint` with the viewport already set to the plot rectangle
/// and the scissor to its clip rectangle.
///
/// `CallbackTrait` is egui's interface (a trait, like a Python abstract base
/// class); egui stores the callback as a trait object (`dyn CallbackTrait`)
/// because each kind of callback is a different type.
struct TraceCallback(TileDraw);

impl egui_wgpu::CallbackTrait for TraceCallback {
    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut eframe::wgpu::RenderPass<'static>,
        _resources: &egui_wgpu::CallbackResources,
    ) {
        self.0.draw(render_pass);
    }
}

/// A gain typed by the user, if valid: `2`, `0.5`, `0,25`, `1e-3`.
fn parse_factor(text: &str) -> Option<f32> {
    let g: f32 = text.trim().replace(',', ".").parse().ok()?;
    (g.is_finite() && (GAIN_LIMITS.0..=GAIN_LIMITS.1).contains(&g)).then_some(g)
}

/// A usable scale: finite and positive, else 1.
fn valid_scale(s: f32) -> f32 {
    if s.is_finite() && s > 0.0 { s } else { 1.0 }
}

/// Moves `v` 5 % of the way to `target` (all the way if `v` isn't set
/// yet). A missing target (NaN: no data) leaves `v` alone.
fn ease(v: &mut f32, target: f32) {
    if !target.is_finite() {
        return;
    }
    *v = if v.is_finite() {
        *v + (target - *v) * 0.05
    } else {
        target
    };
}

fn mirror(a: Align2) -> Align2 {
    match a {
        Align2::RIGHT_TOP => Align2::LEFT_TOP,
        Align2::LEFT_TOP => Align2::RIGHT_TOP,
        other => other,
    }
}

/// `22 kHz`, `1 kHz`, `500 Hz`, `2.5 kHz`.
pub fn rate_text(rate: f64) -> String {
    if rate <= 0.0 {
        "irregular".into()
    } else if rate >= 1000.0 {
        format!("{} kHz", fmt_sig((rate / 1000.0) as f32))
    } else {
        format!("{} Hz", fmt_sig(rate as f32))
    }
}

/// About 4 significant digits, no trailing zeros: `12.5`, `0.003125`, `1250`.
pub fn fmt_sig(v: f32) -> String {
    if v == 0.0 || !v.is_finite() {
        return format!("{v}");
    }
    let digits = (3 - v.abs().log10().floor() as i32).clamp(0, 9) as usize;
    let s = format!("{v:.digits$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// A round grid step (1, 2 or 5 × 10ⁿ s) of at least `min_step` seconds,
/// for a window of `seconds` shown over `max_lines` lines at most.
pub fn nice_step(seconds: f64, max_lines: f64) -> f64 {
    let min_step = seconds / max_lines.max(1.0);
    // An empty or broken span: a step of 0 would make every tick loop
    // (`while tick <= end { tick += step }`) run forever.
    if !(min_step.is_finite() && min_step > 0.0) {
        return seconds.abs().max(1.0);
    }
    let mut step = 10f64.powf(min_step.log10().floor());
    for m in [1.0, 2.0, 5.0, 10.0] {
        if step * m >= min_step {
            step *= m;
            break;
        }
    }
    step
}

/// `t` with as many decimals as the grid step needs: "2 s", "0.5 s", "0.05 s".
pub fn format_seconds(t: f64, step: f64) -> String {
    let decimals = (-step.log10().floor()).max(0.0) as usize;
    format!("{t:.decimals$} s")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_steps_are_round() {
        assert_eq!(nice_step(10.0, 10.0), 1.0);
        assert_eq!(nice_step(10.0, 4.0), 5.0);
        assert_eq!(nice_step(0.5, 10.0), 0.05);
        assert_eq!(nice_step(20.0, 15.0), 2.0);
        for span in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let s = nice_step(span, 10.0);
            assert!(s.is_nan() || s > 0.0, "{span}: {s}");
        }
        assert_eq!(format_seconds(2.0, 1.0), "2 s");
        assert_eq!(format_seconds(0.05, 0.05), "0.05 s");
    }

    #[test]
    fn number_formatting() {
        assert_eq!(fmt_sig(12.5), "12.5");
        assert_eq!(fmt_sig(1250.0), "1250");
        assert_eq!(fmt_sig(0.003125), "0.003125");
        assert_eq!(fmt_sig(-2.0), "-2");
        assert_eq!(rate_text(22_000.0), "22 kHz");
        assert_eq!(rate_text(2_500.0), "2.5 kHz");
        assert_eq!(rate_text(500.0), "500 Hz");
        assert_eq!(rate_text(0.0), "irregular");
    }

    #[test]
    fn gain_multiplies_the_amplitude_and_ignores_the_spacing() {
        let mut t = TimeSeriesTile::new(1);
        t.base = 0.5; // as the first fit would set it: 0.5 pt per unit
        assert_eq!(t.points_per_unit(), 0.5);
        t.change_gain(2.0);
        assert_eq!(
            t.points_per_unit(),
            1.0,
            "twice the gain, twice the amplitude"
        );
        // The channel spacing is not part of the amplitude.
        t.stack = Stack::Px(100.0);
        t.last_lane_h = 100.0;
        assert_eq!(t.points_per_unit(), 1.0);
        t.change_gain(1e12);
        assert_eq!(t.gain, GAIN_LIMITS.1, "clamped");
        t.refit_gain();
        assert!(
            t.base.is_nan() && t.gain == 1.0,
            "\"auto\": fit again, at 1×"
        );
    }

    #[test]
    fn gain_field_accepts_any_positive_factor() {
        assert_eq!(parse_factor("2"), Some(2.0));
        assert_eq!(parse_factor(" 0,25 "), Some(0.25));
        assert_eq!(parse_factor("1e-3"), Some(1e-3));
        assert_eq!(
            parse_factor("5000"),
            Some(5000.0),
            "beyond the slider is fine"
        );
        for bad in ["", "0", "-2", "x", "inf", "1e9"] {
            assert_eq!(parse_factor(bad), None, "{bad:?}");
        }
    }
}

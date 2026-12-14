//! A time-series tile: one stream, stacked channel lanes (UI.md §3.1, §3.4).
//!
//! Still drawn with egui's painter as one mesh of thin rectangles, one
//! min/max span per lane and pixel column; the wgpu renderer of M6 replaces
//! that. Everything else (lanes, scrolling, gain, colours, hover, linked
//! selection, freeze and pan, scroll and sweep) is the final behaviour.
//!
//! The tile never changes app-wide state itself. It returns [`Action`]s and
//! the app applies them after drawing, so a tile only needs to *read* its
//! stream and the shared view settings. (In Rust that also keeps the borrows
//! simple: the tile is borrowed mutably, the slot only for reading.)

use eframe::egui::{
    self, Align, Align2, CursorIcon, FontId, Layout, Mesh, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2,
};

use lslviz_core::Plane;

use super::colour::{Colormap, ColourMode, channel_colour};
use super::layout::TileId;
use super::streams::{Slot, Status, StreamId};
use super::theme::{ACCENT, BORDER, GRID, HIGHLIGHT, SURFACE, WARN};
use super::{TimeAxis, dropdown};
use crate::view::{LiveWindow, Traces};

pub const HEADER_H: f32 = 30.0;
/// Below this lane height, only every n-th label is drawn (UI.md §3.1).
const LABEL_MIN_PX: f32 = 12.0;
const STACK_PX: std::ops::RangeInclusive<f32> = 2.0..=120.0;

/// How lanes fill the tile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stack {
    /// All visible channels in the tile height.
    Fit,
    /// Fixed lane height in points; the tile scrolls.
    Px(f32),
}

/// How signal values map to lane height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gain {
    /// Each channel scaled to its own range.
    AutoChannel,
    /// One scale for the tile: the median channel range.
    AutoTile,
    /// The user's value.
    Fixed,
}

/// Settings shared by all tiles for one frame.
pub struct DrawCtx<'a> {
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
    ShowAll,
    /// Open the Streams panel on this tile's stream.
    OpenChannels,
    /// Pan by this many seconds (positive: back in time). Freezes.
    Pan(f64),
    /// Multiply the window by this factor.
    Zoom(f64),
}

pub struct TimeSeriesTile {
    pub stream: StreamId,
    /// Which plane of the stream's history the tile shows. Switching is
    /// free: the tile just reads the other plane.
    pub input: Plane,
    pub stack: Stack,
    pub gain: Gain,
    /// Signal units per lane height when [`Gain::Fixed`].
    pub fixed_scale: f32,
    pub scale_bar: bool,
    /// Overrides the global colour mode (UI.md §3.5).
    pub colour: Option<ColourMode>,
    pub settings_open: bool,
    /// The pointer is over the body (for `+` / `-`).
    pub hovered: bool,
    // Per-frame state, kept so drawing doesn't allocate.
    tile_scale: f32,
    channel_scale: Vec<f32>,
    scroll_px: f32,
    last_lane_h: f32,
    menu_channel: Option<usize>,
    traces: Traces,
    lanes: Vec<usize>,
}

impl TimeSeriesTile {
    pub fn new(stream: StreamId) -> TimeSeriesTile {
        TimeSeriesTile {
            stream,
            input: Plane::Filtered,
            stack: Stack::Fit,
            gain: Gain::AutoTile,
            fixed_scale: 1.0,
            scale_bar: false,
            colour: None,
            settings_open: false,
            hovered: false,
            tile_scale: f32::NAN,
            channel_scale: Vec::new(),
            scroll_px: 0.0,
            last_lane_h: 20.0,
            menu_channel: None,
            traces: Traces::default(),
            lanes: Vec::new(),
        }
    }

    /// `+` / `-`: more or less gain (switches to a fixed gain).
    pub fn change_gain(&mut self, factor: f32) {
        if self.gain != Gain::Fixed {
            self.fix_gain();
        }
        self.fixed_scale = (self.fixed_scale / factor).max(f32::MIN_POSITIVE);
    }

    /// Switches to a fixed gain that starts where the automatic one is, so
    /// the traces don't jump.
    fn fix_gain(&mut self) {
        self.fixed_scale = self.auto_tile_scale();
        self.gain = Gain::Fixed;
    }

    /// The automatic per-tile scale (signal units per lane).
    fn auto_tile_scale(&self) -> f32 {
        valid_scale(self.tile_scale)
    }

    /// The per-tile scale in use: fixed or automatic.
    fn current_tile_scale(&self) -> f32 {
        if self.gain == Gain::Fixed {
            valid_scale(self.fixed_scale)
        } else {
            self.auto_tile_scale()
        }
    }

    /// Signal units per lane for channel `ch`.
    fn scale_of(&self, ch: usize) -> f32 {
        let s = match self.gain {
            Gain::AutoChannel => self.channel_scale.get(ch).copied().unwrap_or(f32::NAN),
            _ => self.current_tile_scale(),
        };
        if s.is_finite() && s > 0.0 {
            s
        } else {
            self.current_tile_scale()
        }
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
            if self.gain == Gain::Fixed {
                let speed = self.fixed_scale.abs().max(1e-9) * 0.01;
                ui.add(
                    egui::DragValue::new(&mut self.fixed_scale)
                        .range(1e-9..=f32::MAX)
                        .speed(speed)
                        .max_decimals(4),
                )
                .on_hover_text("Signal units per lane (drag, or + / - over the tile)");
            }
            let selected = match self.gain {
                Gain::AutoChannel => "auto/ch",
                Gain::AutoTile => "auto",
                Gain::Fixed => "fixed",
            };
            let mut gain = self.gain;
            egui::ComboBox::from_id_salt(("gain", id))
                .selected_text(selected)
                .width(70.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut gain, Gain::AutoTile, "auto (per tile)");
                    ui.selectable_value(&mut gain, Gain::AutoChannel, "auto (per channel)");
                    ui.selectable_value(&mut gain, Gain::Fixed, "fixed");
                });
            self.set_gain(gain);
            ui.weak("Gain");
            let mut px = self.last_lane_h.clamp(*STACK_PX.start(), *STACK_PX.end());
            if ui
                .add(
                    egui::Slider::new(&mut px, STACK_PX)
                        .logarithmic(true)
                        .show_value(false),
                )
                .on_hover_text("Lane height (Shift + wheel). Fit: ≡ menu")
                .changed()
            {
                self.stack = Stack::Px(px);
            }
            ui.weak("Stack");
        });
        gear
    }

    fn set_gain(&mut self, gain: Gain) {
        if gain == Gain::Fixed && self.gain != Gain::Fixed {
            self.fix_gain();
        } else {
            self.gain = gain;
        }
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
            .max(2);
        let col_w = plot.width() / cols as f32;
        // The plane this tile shows. Sample indices are the same in both
        // planes, so `frozen_end` and the window apply unchanged.
        let store = sub.store.plane(self.input);
        let end = if t.frozen {
            // Frozen: stand still, panned back by `pan_s`. Once the frozen
            // span starts to drop out of the history, follow the oldest
            // data instead of showing an emptying tile.
            let e = slot.frozen_end.unwrap_or_else(|| store.written());
            let oldest_full = store.readable().start + (t.window_s * rate) as u64;
            e.saturating_sub((t.pan_s * rate).round() as u64)
                .max(oldest_full)
                .min(store.written())
        } else {
            store.written()
        };
        let win = LiveWindow::new(end, rate, t.window_s, cols);
        self.traces.compute(store, &self.lanes, &win);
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
            if zoom != 1.0 {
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
        let thin = cx.line_px / ppp;
        let gap = if t.sweep { (cols / 100).max(2) } else { 0 };
        let mut mesh = Mesh::default();
        mesh.reserve_vertices(4 * cols * self.lanes.len());
        mesh.reserve_triangles(2 * cols * self.lanes.len());
        let order = (0..self.lanes.len())
            .filter(|&i| Some(i) != selected)
            .chain(selected);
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
            let thick = if is_sel { thin.max(2.0 / ppp) } else { thin };
            let base = lane_top(first + i) + lane_h / 2.0;
            let ppu = lane_h / self.scale_of(ch);
            let center = self.traces.center(i);
            for (k, s) in self.traces.channel(i).iter().enumerate() {
                if s[0].is_nan() || k < gap {
                    continue;
                }
                let slot_k = if t.sweep {
                    ((win.first + k as u64) % cols as u64) as usize
                } else {
                    k
                };
                let x = plot.left() + slot_k as f32 * col_w;
                let top = (base - (s[1] - center) * ppu).clamp(plot.top(), plot.bottom());
                let bottom = (base - (s[0] - center) * ppu)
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
        traces_painter.add(Shape::mesh(mesh));
        if t.sweep {
            let newest = ((win.first + cols as u64 - 1) % cols as u64) as f32 + 1.0;
            traces_painter.vline(
                plot.left() + newest * col_w,
                plot.y_range(),
                Stroke::new(1.0, ACCENT.get(cx.dark)),
            );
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

        if self.scale_bar && self.gain != Gain::AutoChannel {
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
                format!("{} /lane", fmt_sig(self.current_tile_scale())),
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
                (slot_k + cols - (win.first % cols as u64) as usize) % cols
            } else {
                slot_k
            };
            let ago = (cols - k) as f64 * win.spc / rate + if t.frozen { t.pan_s } else { 0.0 };
            let value = lane
                .checked_sub(first)
                .filter(|&i| i < self.lanes.len())
                .map(|i| self.traces.channel(i)[k])
                .filter(|s| !s[0].is_nan());
            let label = slot.labels[ch].clone();
            let text = match value {
                Some([lo, hi]) => {
                    format!("{label}   −{ago:.3} s\n{} … {}", fmt_sig(lo), fmt_sig(hi))
                }
                None => format!("{label}   −{ago:.3} s\nno data"),
            };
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
                let m10 = "PSD and TFR tiles arrive in milestone M10";
                ui.add_enabled(false, egui::Button::new(format!("PSD of {label}")))
                    .on_disabled_hover_text(m10);
                ui.add_enabled(false, egui::Button::new(format!("Add {label} to PSD…")))
                    .on_disabled_hover_text(m10);
                ui.add_enabled(false, egui::Button::new(format!("TFR of {label}")))
                    .on_disabled_hover_text(m10);
                ui.separator();
                if ui.button(format!("Select {label}")).clicked() {
                    actions.push(Action::Select(ch));
                }
                if ui.button(format!("Hide {label}")).clicked() {
                    actions.push(Action::Hide(ch));
                }
                ui.add_enabled(false, egui::Button::new("Exclude from CAR"))
                    .on_disabled_hover_text("Filters and CAR arrive in milestone M9");
                ui.separator();
                if ui.button("Show / hide channels…").clicked() {
                    actions.push(Action::OpenChannels);
                }
            });
        }
    }

    /// Eases automatic scales towards their targets so traces don't jump
    /// every frame.
    fn update_scales(&mut self) {
        if self.gain == Gain::Fixed {
            return;
        }
        if let Some(r) = self.traces.typical_range() {
            ease(&mut self.tile_scale, r * 1.5);
        }
        if self.gain == Gain::AutoChannel {
            let n = self.lanes.iter().max().map_or(0, |&m| m + 1);
            if self.channel_scale.len() < n {
                self.channel_scale.resize(n, f32::NAN);
            }
            for (i, &ch) in self.lanes.iter().enumerate() {
                if let Some(r) = self.traces.range(i) {
                    ease(&mut self.channel_scale[ch], r * 1.5);
                }
            }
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

                        ui.label("Stack");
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
                        ui.vertical(|ui| {
                            let mut gain = self.gain;
                            ui.radio_value(&mut gain, Gain::AutoTile, "auto per tile");
                            ui.radio_value(&mut gain, Gain::AutoChannel, "auto per channel");
                            ui.radio_value(&mut gain, Gain::Fixed, "fixed");
                            self.set_gain(gain);
                        });
                        ui.end_row();

                        ui.label("Scale bar");
                        ui.add_enabled(
                            self.gain != Gain::AutoChannel,
                            egui::Checkbox::without_text(&mut self.scale_bar),
                        )
                        .on_disabled_hover_text("Each channel has its own scale");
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

/// A usable scale: finite and positive, else 1.
fn valid_scale(s: f32) -> f32 {
    if s.is_finite() && s > 0.0 { s } else { 1.0 }
}

fn ease(v: &mut f32, target: f32) {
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
    fn gain_keys_switch_to_fixed() {
        let mut t = TimeSeriesTile::new(1);
        t.tile_scale = 8.0;
        t.change_gain(2.0);
        assert_eq!(t.gain, Gain::Fixed);
        assert_eq!(
            t.fixed_scale, 4.0,
            "twice the gain: half the units per lane"
        );
        t.change_gain(0.5);
        assert_eq!(t.fixed_scale, 8.0);

        // Choosing "fixed" starts from the automatic scale.
        let mut t = TimeSeriesTile::new(1);
        t.tile_scale = 3.0;
        t.set_gain(Gain::AutoChannel);
        t.set_gain(Gain::Fixed);
        assert_eq!(t.fixed_scale, 3.0);
    }
}

//! Everything around the tiles: tab bar, quick bar, status bar, the
//! drop-down panels, the "Add tile" dialog and the Playback tab
//! (UI.md §2–4).
//!
//! These are more `impl App` blocks: Rust lets a type's methods be spread
//! over several files of the same module tree, and child modules may use
//! the parent's private fields.
//!
//! Controls for features of later milestones are shown but disabled, with
//! a hover note naming the milestone, so the layout is final already.

use std::sync::atomic::Ordering;

use eframe::egui::{self, Button, RichText, Ui};

use super::colour::{Colormap, ColourMode};
use super::streams::Status;
use super::theme::{ACCENT, OK, ThemeChoice, WARN};
use super::timeseries::{fmt_sig, rate_text};
use super::{
    AddTile, App, HISTORY_S, NewTile, Panel, Pick, PlaceChoice, Tab, TileKind, WINDOWS_S, dropdown,
};
use lslviz_core::Plane;
use lslviz_dsp::chain::MAX_FRACTION;
use lslviz_dsp::{Notch, NotchPlan};

/// A frequency field for the Filters panel. Returns `true` when an edit is
/// finished (typed and confirmed, or a drag released): the filters are
/// rebuilt then, not on every frame of a drag.
fn hz_field(ui: &mut Ui, value: &mut f64, max: f64, enabled: bool) -> bool {
    let speed = (*value * 0.01).max(0.001);
    let r = ui.add_enabled(
        enabled,
        egui::DragValue::new(value)
            .range(0.01..=max.floor())
            .speed(speed)
            .max_decimals(2)
            .suffix(" Hz"),
    );
    r.drag_stopped() || (r.changed() && !r.dragged())
}

impl App {
    pub(super) fn tab_bar(&mut self, ui: &mut Ui) {
        let dark = ui.visuals().dark_mode;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("dp-lslviz")
                    .monospace()
                    .color(ACCENT.get(dark)),
            );
            ui.add_space(16.0);
            for (tab, label, key) in [
                (Tab::Viz, "Viz", "Ctrl+1"),
                (Tab::Playback, "Playback", "Ctrl+2"),
            ] {
                let text = RichText::new(label).size(15.0);
                let text = if self.tab == tab { text.strong() } else { text };
                if ui
                    .add(Button::selectable(self.tab == tab, text).frame(false))
                    .on_hover_text(key)
                    .clicked()
                {
                    self.tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.workspace_menu(ui);
                let label = if dark { "◐ Dark" } else { "◐ Light" };
                if ui
                    .button(label)
                    .on_hover_text("Switch light / dark (Ctrl+Shift+L). Follow OS: Display panel")
                    .clicked()
                {
                    self.toggle_theme(ui.ctx());
                }
                self.workspace_status(ui, dark);
            });
        });
    }

    /// Workspace ▾ (UI.md §3.2, §6.6).
    fn workspace_menu(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let path = self.ws.path.clone();
        let busy = self.ws.busy();
        // What was chosen; done after the menu, which borrows `self`.
        let mut save = false;
        let mut save_as = false;
        let mut open = false;
        let mut recent = None;
        let mut set_default = None;
        ui.menu_button("Workspace ▾", |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                save = ui
                    .add(Button::new("Save").shortcut_text("Ctrl+S"))
                    .on_hover_text("Changes are also saved automatically, 2 s after the last one")
                    .clicked();
                save_as = ui
                    .add(Button::new("Save as…").shortcut_text("Ctrl+Shift+S"))
                    .clicked();
                open = ui
                    .add(Button::new("Open…").shortcut_text("Ctrl+O"))
                    .clicked();
                ui.menu_button("Recent", |ui| {
                    let list = &self.ws.settings.recent_workspaces;
                    if list.is_empty() {
                        ui.weak("none yet");
                    }
                    for p in list {
                        let name = p.file_name().map_or_else(
                            || p.display().to_string(),
                            |n| n.to_string_lossy().into_owned(),
                        );
                        if ui
                            .button(name)
                            .on_hover_text(p.display().to_string())
                            .clicked()
                        {
                            recent = Some(p.clone());
                        }
                    }
                });
            });
            ui.separator();
            let default = self.ws.settings.default_workspace.clone();
            let is_default = path.is_some() && path == default;
            let can_save = self.ws.can_save_settings();
            if ui
                .add_enabled(
                    can_save && path.is_some() && !is_default,
                    Button::new("Use as default workspace"),
                )
                .on_hover_text("Opened when dp-lslviz starts without --workspace")
                .on_disabled_hover_text(if !can_save {
                    "settings.yaml can't be saved (see the tab bar)"
                } else if is_default {
                    "This is the default workspace"
                } else {
                    "Save the workspace to a file first"
                })
                .clicked()
            {
                set_default = Some(path.clone());
            }
            if let Some(d) = &default
                && ui
                    .add_enabled(can_save, Button::new("Start with an empty canvas"))
                    .on_hover_text(format!("Now: {}", d.display()))
                    .clicked()
            {
                set_default = Some(None);
            }
            if let Some(p) = &path {
                ui.separator();
                ui.weak(p.display().to_string());
            }
        });
        if save {
            self.save_workspace(&ctx);
        }
        if save_as {
            self.ask_save_as(&ctx);
        }
        if open {
            self.ask_open(&ctx);
        }
        if let Some(p) = recent {
            self.open_workspace(&ctx, p);
        }
        if let Some(d) = set_default {
            self.ws.settings.default_workspace = d;
        }
    }

    /// `✓ saved` / `● unsaved` and the workspace's name, or a problem.
    fn workspace_status(&self, ui: &mut Ui, dark: bool) {
        let ws = &self.ws;
        if let Some(e) = ws.error.as_ref().or(ws.settings_error.as_ref()) {
            ui.colored_label(WARN.get(dark), "⚠ workspace")
                .on_hover_text(e);
        }
        let (text, hover) = match (ws.title(), ws.dirty) {
            (None, _) => (
                "default workspace · not saved".to_string(),
                "Workspace ▾ → Save as… keeps this layout and saves every change".to_string(),
            ),
            (Some(t), false) => (
                format!("{t} · ✓ saved"),
                ws.path
                    .as_ref()
                    .map_or_else(String::new, |p| p.display().to_string()),
            ),
            (Some(t), true) => (
                format!("{t} · ● unsaved"),
                "Saved automatically 2 s after the last change".to_string(),
            ),
        };
        ui.label(RichText::new(text).monospace().weak())
            .on_hover_text(hover);
    }

    pub(super) fn quick_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("+ Tile")
                .on_hover_text("Add a tile (also: right-click a channel)")
                .clicked()
            {
                let pick = self
                    .focused
                    .and_then(|t| self.tiles.get(&t))
                    .map(|t| Pick::Slot(t.stream()))
                    .or_else(|| {
                        self.found
                            .iter()
                            .find(|f| f.is_trace)
                            .map(|f| Pick::Found(f.meta.uid.clone()))
                    });
                // The linked selection preselects the channel for spectra.
                let channel = match (&pick, self.selected) {
                    (Some(Pick::Slot(s)), Some((sel, ch))) if *s == sel => ch,
                    _ => 0,
                };
                self.add_tile = Some(AddTile {
                    pick,
                    place: self.last_place,
                    kind: TileKind::Series,
                    channels: vec![channel],
                    input: Plane::Filtered,
                });
                self.refresh();
            }
            for (panel, label) in [
                (Panel::Streams, "Streams ▾"),
                (Panel::Filters, "Filters ▾"),
                (Panel::Display, "Display ▾"),
            ] {
                let open = self.panel == Some(panel);
                let r = ui.add(Button::selectable(open, label));
                if r.clicked() {
                    self.panel = if open { None } else { Some(panel) };
                    if panel == Panel::Streams && !open {
                        self.refresh();
                        if self.panel_stream.is_none() {
                            self.panel_stream = self.focused.and_then(|t| self.tiles.get(&t)).map(|t| t.stream());
                        }
                    }
                }
                if self.panel == Some(panel) {
                    self.panel_anchor = r.rect;
                }
            }
            ui.separator();

            ui.weak("Window");
            egui::ComboBox::from_id_salt("window")
                .selected_text(format!("{} s", fmt_sig(self.time.window_s as f32)))
                .width(64.0)
                .show_ui(ui, |ui| {
                    for w in WINDOWS_S {
                        ui.selectable_value(&mut self.time.window_s, w, format!("{} s", fmt_sig(w as f32)));
                    }
                })
                .response
                .on_hover_text("Visible time span, shared by all time-series tiles (Ctrl + wheel)");
            ui.separator();

            ui.selectable_value(&mut self.time.sweep, false, "Scroll");
            ui.selectable_value(&mut self.time.sweep, true, "Sweep");
            ui.separator();

            let frozen = self.time.frozen;
            let label = if frozen {
                format!("▶ Live  (−{} s)", fmt_sig(self.time.pan_s as f32))
            } else {
                "‖ Freeze".to_string()
            };
            if ui
                .add(Button::selectable(frozen, label))
                .on_hover_text("Space. Ingest continues; drag a tile or scroll sideways to pan back through the 20 s history")
                .clicked()
            {
                self.set_frozen(!frozen);
            }
            ui.separator();

            ui.weak("Mains");
            for hz in [50, 60] {
                if ui
                    .selectable_value(&mut self.mains_hz, hz, format!("{hz} Hz"))
                    .on_hover_text("Mains frequency for the notch filter")
                    .changed()
                {
                    for s in &mut self.slots {
                        if s.filter_ui.notch {
                            s.commit_filters(f64::from(hz));
                        }
                    }
                }
            }
            ui.separator();

            ui.weak("Colour");
            for m in ColourMode::ALL {
                ui.selectable_value(&mut self.colour, m, m.label());
            }
        });
    }

    pub(super) fn status_bar(&mut self, ui: &mut Ui) {
        let dark = ui.visuals().dark_mode;
        ui.horizontal(|ui| {
            ui.style_mut().override_font_id = Some(egui::FontId::monospace(11.5));
            let n = self.slots.len();
            let live = self
                .slots
                .iter()
                .filter(|s| s.status() == Status::Live)
                .count();
            let dot = if n == 0 {
                ui.visuals().weak_text_color()
            } else if live == n {
                OK.get(dark)
            } else {
                WARN.get(dark)
            };
            ui.colored_label(dot, "●");
            let drops: u64 = self
                .slots
                .iter()
                .filter_map(|s| s.sub.as_ref())
                .map(|s| s.stats.missing.load(Ordering::Relaxed))
                .sum();
            let streams = if live == n {
                format!("{n} streams")
            } else {
                format!("{live}/{n} streams live")
            };
            ui.label(format!(
                "{streams} · {:.2} MS/s · drops {drops}",
                self.meter.values_per_s / 1e6
            ))
            .on_hover_text("Streams shown, channel values per second, samples missing");
            ui.separator();

            let m = &self.meter;
            let fps = if self.tab == Tab::Viz {
                format!(
                    "{:.0} fps · UI {:.2} ms (tiles {:.2})",
                    m.fps, m.ui_ms, m.tiles_ms
                )
            } else {
                "– fps (Viz hidden)".to_string()
            };
            let cpu = self
                .sampler
                .as_ref()
                .and_then(|s| s.cpu_percent())
                .map_or("n/a".into(), |c| format!("{c:.1} %"));
            let rss = self
                .sampler
                .as_ref()
                .and_then(|s| s.resident_bytes())
                .map_or("n/a".into(), |b| format!("{:.0} MB", b as f64 / 1e6));
            ui.label(format!("{fps} · CPU {cpu} · RAM {rss}"))
                .on_hover_text(
                    "UI: CPU time per frame in our code (tiles: the part spent in the tiles; \
                     the rest is panels, bars and egui's own layout). Not included: egui's \
                     tessellation and GPU submission after the frame.\n\
                     CPU: this process in % of one core. RAM: resident memory.",
                );
            ui.separator();

            if let Some(g) = &self.gpu {
                let pref = if g.software {
                    "software"
                } else if g.high_perf {
                    "high performance"
                } else {
                    "low power"
                };
                ui.label(format!("GPU {} ({pref})", g.name));
            }
            if let Some(e) = &self.lookup_error {
                ui.separator();
                ui.colored_label(ui.visuals().error_fg_color, format!("discovery: {e}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.playback.mini_transport(ui);
            });
        });
    }

    /// The open drop-down panel, if any.
    pub(super) fn panels(&mut self, ctx: &egui::Context) {
        let Some(panel) = self.panel else { return };
        let anchor = self.panel_anchor;
        let id = egui::Id::unique(("panel", panel as u8));
        // `dropdown` takes a closure that needs `&mut self`; `self` is not
        // borrowed elsewhere during the call, so that's allowed.
        let keep = dropdown(ctx, id, anchor, false, |ui| match panel {
            Panel::Streams => self.streams_panel(ui),
            Panel::Filters => self.filters_panel(ui),
            Panel::Display => self.display_panel(ui),
        });
        if !keep {
            self.panel = None;
        }
    }

    fn streams_panel(&mut self, ui: &mut Ui) {
        let dark = ui.visuals().dark_mode;
        ui.set_width(560.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("STREAMS ON THE NETWORK").small().strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = self.discovery.as_ref().is_some_and(|d| d.busy());
                if busy {
                    ui.spinner();
                } else if ui.small_button("↻").on_hover_text("Look again").clicked() {
                    self.refresh();
                }
                if let Some(t) = self.last_lookup {
                    ui.weak(format!("refreshed {:.0} s ago", t.elapsed().as_secs_f64()));
                }
            });
        });
        ui.add_space(4.0);

        // Name of the tile "right / below" refers to, for the hover text.
        let reference = self.reference_name();
        let mut add = None;
        egui::Grid::new("streams-grid")
            .num_columns(4)
            .spacing([12.0, 6.0])
            .striped(true)
            .show(ui, |ui| {
                for s in &self.slots {
                    let (dot, colour) = match s.status() {
                        Status::Live => ("●", OK.get(dark)),
                        Status::Lost => ("◌", WARN.get(dark)),
                        Status::Waiting => ("◌", WARN.get(dark)),
                    };
                    ui.colored_label(colour, dot);
                    if ui
                        .selectable_label(self.panel_stream == Some(s.id), &s.meta.name)
                        .on_hover_text("Show this stream's channels below")
                        .clicked()
                    {
                        self.panel_stream = Some(s.id);
                    }
                    ui.label(
                        RichText::new(format!(
                            "{} · {} ch · {}",
                            s.meta.stream_type,
                            s.meta.channels,
                            rate_text(s.meta.rate)
                        ))
                        .monospace()
                        .weak(),
                    );
                    let note = match s.status() {
                        Status::Live => "shown",
                        Status::Lost => "lost",
                        Status::Waiting => "waiting",
                    };
                    ui.colored_label(colour, note);
                    ui.end_row();
                }
                for m in &mut self.marker_slots {
                    let (dot, colour) = match m.status() {
                        Status::Live => ("●", OK.get(dark)),
                        Status::Lost | Status::Waiting => ("◌", WARN.get(dark)),
                    };
                    ui.colored_label(colour, dot);
                    ui.label(&m.meta.name);
                    ui.label(
                        RichText::new(format!(
                            "{} · {} ch · markers",
                            m.meta.stream_type, m.meta.channels
                        ))
                        .monospace()
                        .weak(),
                    );
                    ui.checkbox(&mut m.shown, "shown")
                        .on_hover_text("Draw this stream's markers in every time-series tile");
                    ui.end_row();
                }
                for f in &self.found {
                    ui.weak("○");
                    ui.label(&f.meta.name);
                    ui.label(
                        RichText::new(format!(
                            "{} · {} ch · {}",
                            f.meta.stream_type,
                            f.meta.channels,
                            rate_text(f.meta.rate)
                        ))
                        .monospace()
                        .weak(),
                    );
                    ui.horizontal(|ui| {
                        if !f.is_trace {
                            ui.weak("markers");
                        } else if let Some(r) = &reference {
                            for (choice, label, side) in [
                                (PlaceChoice::RightOfSelected, "+ → Right", "right of"),
                                (PlaceChoice::BelowSelected, "+ ↓ Below", "below"),
                            ] {
                                if ui
                                    .small_button(label)
                                    .on_hover_text(format!("New tile {side} {r}"))
                                    .clicked()
                                {
                                    add = Some((f.meta.uid.clone(), choice));
                                }
                            }
                        } else if ui.button("+ Tile").clicked() {
                            add = Some((f.meta.uid.clone(), PlaceChoice::NewColumn));
                        }
                    });
                    ui.end_row();
                }
            });
        if self.slots.is_empty() && self.found.is_empty() {
            ui.weak("No streams found yet. Discovery keeps looking every few seconds.");
        }
        if let Some((uid, choice)) = add {
            if choice != PlaceChoice::NewColumn {
                self.last_place = choice;
            }
            let place = self.place_for(choice);
            self.add_tile(Pick::Found(uid), place, NewTile::Series);
            self.panel_stream = self.slots.last().map(|s| s.id);
        }

        let Some(sid) = self.panel_stream.filter(|id| self.slot(*id).is_some()) else {
            return;
        };
        ui.separator();
        let filter = self.channel_filter.to_lowercase();
        let mains = f64::from(self.mains_hz);
        let group_channels = &mut self.group_channels;
        let Some(slot) = self.slots.iter_mut().find(|s| s.id == sid) else {
            return;
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("CHANNELS OF {}", slot.meta.name.to_uppercase()))
                    .small()
                    .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.channel_filter)
                        .hint_text("filter, e.g. Ch1")
                        .desired_width(160.0),
                );
            });
        });
        let matches = |label: &str| filter.is_empty() || label.to_lowercase().contains(&filter);
        ui.horizontal(|ui| {
            let labels = slot.labels.clone();
            let m = |ch: usize| matches(&labels[ch]);
            if ui.button("All").clicked() {
                slot.update_hidden(|ch, h| if m(ch) { false } else { h });
            }
            if ui.button("None").clicked() {
                slot.update_hidden(|ch, h| if m(ch) { true } else { h });
            }
            if ui.button("Invert").clicked() {
                slot.update_hidden(|ch, h| if m(ch) { !h } else { h });
            }
            ui.checkbox(group_channels, "group by type / name prefix");
        });

        let mut toggles: Vec<(usize, bool)> = Vec::new();
        egui::ScrollArea::vertical()
            .max_height(280.0)
            .show(ui, |ui| {
                let groups: Vec<Option<usize>> = if *group_channels {
                    (0..slot.group_names.len()).map(Some).collect()
                } else {
                    vec![None]
                };
                for g in groups {
                    let chans: Vec<usize> = (0..slot.labels.len())
                        .filter(|&ch| g.is_none_or(|g| slot.group[ch] == g))
                        .filter(|&ch| matches(&slot.labels[ch]))
                        .collect();
                    if chans.is_empty() {
                        continue;
                    }
                    if let Some(g) = g {
                        let name = &slot.group_names[g];
                        ui.label(
                            RichText::new(if name.is_empty() { "(no group)" } else { name })
                                .strong(),
                        );
                    }
                    egui::Grid::new(("channel-grid", sid, g))
                        .num_columns(6)
                        .show(ui, |ui| {
                            for (i, &ch) in chans.iter().enumerate() {
                                let mut shown = !slot.is_hidden(ch);
                                if ui
                                    .checkbox(
                                        &mut shown,
                                        RichText::new(&slot.labels[ch]).monospace(),
                                    )
                                    .changed()
                                {
                                    toggles.push((ch, !shown));
                                }
                                if i % 6 == 5 {
                                    ui.end_row();
                                }
                            }
                        });
                }
            });
        for (ch, hidden) in toggles {
            slot.set_hidden(ch, hidden);
        }
        ui.horizontal(|ui| {
            ui.weak(format!(
                "{} of {} shown · hidden in every tile of this stream",
                slot.visible().len(),
                slot.meta.channels
            ));
        });
        // CAR exclusions: set from a channel's right-click menu in a tile.
        let excluded = &slot.filter_ui.car_exclude;
        if !excluded.is_empty() {
            let names: Vec<&str> = excluded
                .iter()
                .filter_map(|&ch| slot.labels.get(ch).map(String::as_str))
                .collect();
            let mut clear = false;
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("excluded from CAR: {}", names.join(" ")));
                clear = ui.small_button("include all").clicked();
            });
            if clear {
                slot.filter_ui.car_exclude.clear();
                slot.commit_filters(mains);
            }
        }
    }

    fn filters_panel(&mut self, ui: &mut Ui) {
        let dark = ui.visuals().dark_mode;
        ui.set_width(460.0);
        ui.label(RichText::new("FILTERS").small().strong());
        // Re-filtering the history needs the raw plane (docs: Architecture §1.3).
        let raw = self.raw_history_s;
        ui.weak(if raw <= 0.0 {
            "Per stream. Changes apply to new data only (no raw history: --raw-history 0)."
                .to_string()
        } else if raw >= HISTORY_S {
            "Per stream. Changes re-filter the whole history.".to_string()
        } else {
            format!("Per stream. Changes re-filter the last {raw} s (the raw history).")
        });
        ui.weak("Causal (as live): filters delay the signal a little, as any real-time filter.");
        ui.add_space(6.0);
        if self.slots.is_empty() {
            ui.weak("No streams shown.");
        }
        let mains = f64::from(self.mains_hz);
        for s in &mut self.slots {
            ui.label(RichText::new(&s.meta.name).strong());
            let max = MAX_FRACTION * s.meta.rate;
            let notch = match NotchPlan::for_rate(Notch::new(mains), s.meta.rate) {
                NotchPlan::Comb { delay } => {
                    format!("comb: all harmonics (fs / {mains} = {delay})")
                }
                NotchPlan::Biquads { count, up_to_hz } => {
                    format!("{count} biquads, harmonics up to {up_to_hz:.0} Hz")
                }
            };
            let f = &mut s.filter_ui;
            let mut commit = false;
            egui::Grid::new(("filters", s.id))
                .num_columns(2)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    commit |= ui.checkbox(&mut f.car, "CAR").changed();
                    ui.weak("subtract the mean of all channels");
                    ui.end_row();
                    commit |= ui
                        .checkbox(&mut f.high_pass, "High-pass")
                        .on_hover_text("4th-order Butterworth. With a low-pass: a band-pass")
                        .changed();
                    commit |= hz_field(ui, &mut f.high_pass_hz, max, f.high_pass);
                    ui.end_row();
                    commit |= ui
                        .checkbox(&mut f.low_pass, "Low-pass")
                        .on_hover_text("4th-order Butterworth. With a high-pass: a band-pass")
                        .changed();
                    commit |= hz_field(ui, &mut f.low_pass_hz, max, f.low_pass);
                    ui.end_row();
                    commit |= ui
                        .checkbox(&mut f.notch, format!("Notch {mains} Hz"))
                        .on_hover_text(
                            "Mains and its harmonics, 2 Hz wide; keeps DC. Mains: quick bar",
                        )
                        .changed();
                    ui.weak(notch);
                    ui.end_row();
                });
            if commit {
                s.commit_filters(mains);
            }
            if let Some(e) = &s.filter_error {
                ui.colored_label(WARN.get(dark), e);
            } else if s.refiltering() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("re-filtering the history…");
                });
            }
            ui.add_space(6.0);
        }
    }

    fn display_panel(&mut self, ui: &mut Ui) {
        ui.set_width(380.0);
        ui.label(RichText::new("DISPLAY").small().strong());
        ui.add_space(4.0);
        let ctx = ui.ctx().clone();
        egui::Grid::new("display-grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("Theme");
                ui.horizontal(|ui| {
                    for (choice, label) in [
                        (ThemeChoice::FollowOs, "Follow OS"),
                        (ThemeChoice::Dark, "Dark"),
                        (ThemeChoice::Light, "Light"),
                    ] {
                        if ui.radio(self.theme == choice, label).clicked() {
                            self.theme = choice;
                            choice.apply(&ctx);
                        }
                    }
                });
                ui.end_row();

                ui.label("Frame-rate cap");
                ui.add(egui::Slider::new(&mut self.fps_cap, 10.0..=240.0).suffix(" fps").max_decimals(0))
                    .on_hover_text("Live tiles redraw at most this often. Default 60 (30 on a software adapter)");
                ui.end_row();

                ui.label("Line width");
                ui.add(egui::Slider::new(&mut self.line_px, 1.0..=3.0).suffix(" px").step_by(0.5));
                ui.end_row();

                ui.label("Axis labels");
                ui.checkbox(&mut self.axis_labels, "time axis under each tile");
                ui.end_row();

                ui.label("Trace renderer");
                let available = self.gpu.as_ref().is_some_and(|g| g.traces.is_some());
                ui.add_enabled(
                    available,
                    egui::Checkbox::new(&mut self.gpu_traces, "GPU (new columns only)"),
                )
                .on_hover_text(
                    "Off: egui meshes rebuilt every frame (the old renderer, for comparison)",
                )
                .on_disabled_hover_text("This GPU can't run the trace renderer; using egui meshes");
                ui.end_row();

                ui.label("Markers");
                ui.checkbox(&mut self.show_markers, "vertical lines with labels")
                    .on_hover_text("All marker streams, in every time-series tile. Per stream: Streams panel");
                ui.end_row();

                ui.label("Sequential map");
                ui.horizontal(|ui| {
                    for m in [Colormap::Viridis, Colormap::Cividis] {
                        ui.radio_value(&mut self.colormap, m, m.label());
                    }
                });
                ui.end_row();

                ui.label("Categorical");
                ui.weak("Okabe-Ito, 8 colours, colour-blind safe");
                ui.end_row();

                ui.label("GPU");
                ui.vertical(|ui| {
                    if let Some(g) = &self.gpu {
                        ui.label(&g.name);
                    }
                    ui.weak("Low power by default. WGPU_POWER_PREF=high at start opts into the high-performance GPU.");
                });
                ui.end_row();
            });
    }

    pub(super) fn add_tile_dialog(&mut self, ctx: &egui::Context) {
        // Read before `dialog` borrows `self.add_tile` mutably: while that
        // borrow lives, `self` can't be lent out as a whole.
        let reference = self.reference_name();
        let Some(dialog) = &mut self.add_tile else {
            return;
        };
        let mut add = None;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("add-tile")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Add tile");
            ui.add_space(8.0);
            egui::Grid::new("add-tile-grid")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    // The picked stream's rate and channel names. (Found
                    // streams are not connected yet: their names come with
                    // the full metadata, so they are numbered here.)
                    let (rate, labels): (f64, Vec<String>) = match &dialog.pick {
                        Some(Pick::Slot(id)) => self
                            .slots
                            .iter()
                            .find(|s| s.id == *id)
                            .map_or((0.0, Vec::new()), |s| (s.meta.rate, s.labels.clone())),
                        Some(Pick::Found(uid)) => self
                            .found
                            .iter()
                            .find(|f| f.meta.uid == *uid)
                            .map_or((0.0, Vec::new()), |f| {
                                (
                                    f.meta.rate,
                                    (1..=f.meta.channels).map(|i| format!("Ch{i}")).collect(),
                                )
                            }),
                        None => (0.0, Vec::new()),
                    };
                    let regular = rate > 0.0;
                    ui.label("Kind");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut dialog.kind, TileKind::Series, "Time series");
                        ui.add_enabled_ui(regular, |ui| {
                            ui.radio_value(&mut dialog.kind, TileKind::Psd, "PSD");
                            ui.radio_value(&mut dialog.kind, TileKind::Tfr, "TFR");
                        })
                        .response
                        .on_disabled_hover_text("Spectra need a stream with a regular rate");
                    });
                    if !regular {
                        dialog.kind = TileKind::Series;
                    }
                    ui.end_row();

                    ui.label("Stream");
                    let name = |p: &Pick| match p {
                        Pick::Slot(id) => self
                            .slots
                            .iter()
                            .find(|s| s.id == *id)
                            .map(|s| stream_text(&s.meta.name, s.meta.channels, s.meta.rate)),
                        Pick::Found(uid) => self
                            .found
                            .iter()
                            .find(|f| f.meta.uid == *uid)
                            .map(|f| stream_text(&f.meta.name, f.meta.channels, f.meta.rate)),
                    };
                    let current = dialog
                        .pick
                        .as_ref()
                        .and_then(name)
                        .unwrap_or_else(|| "choose…".into());
                    egui::ComboBox::from_id_salt("add-tile-stream")
                        .selected_text(current)
                        .width(300.0)
                        .show_ui(ui, |ui| {
                            for s in &self.slots {
                                let p = Pick::Slot(s.id);
                                let text = stream_text(&s.meta.name, s.meta.channels, s.meta.rate);
                                ui.selectable_value(&mut dialog.pick, Some(p), text);
                            }
                            for f in self.found.iter().filter(|f| f.is_trace) {
                                let p = Pick::Found(f.meta.uid.clone());
                                let text = stream_text(&f.meta.name, f.meta.channels, f.meta.rate);
                                ui.selectable_value(&mut dialog.pick, Some(p), text);
                            }
                            if self.slots.is_empty() && self.found.is_empty() {
                                ui.weak("no streams found yet");
                            }
                        });
                    ui.end_row();

                    dialog.channels.retain(|&c| c < labels.len());
                    match dialog.kind {
                        TileKind::Series => {
                            ui.label("Channels");
                            ui.weak("the whole stream; hide channels later in Streams");
                        }
                        TileKind::Psd => {
                            ui.label("Channels");
                            ui.vertical(|ui| {
                                ui.weak("several, overlaid");
                                egui::ScrollArea::vertical()
                                    .max_height(160.0)
                                    .id_salt("add-tile-channels")
                                    .show(ui, |ui| {
                                        for (ch, label) in labels.iter().enumerate() {
                                            let mut on = dialog.channels.contains(&ch);
                                            if ui.checkbox(&mut on, label).changed() {
                                                if on {
                                                    dialog.channels.push(ch);
                                                } else {
                                                    dialog.channels.retain(|&c| c != ch);
                                                }
                                            }
                                        }
                                    });
                            });
                        }
                        TileKind::Tfr => {
                            ui.label("Channel");
                            let current = dialog.channels.first().copied().unwrap_or(0);
                            let mut pick = current;
                            egui::ComboBox::from_id_salt("add-tile-tfr-channel")
                                .selected_text(labels.get(current).cloned().unwrap_or_default())
                                .height(240.0)
                                .show_ui(ui, |ui| {
                                    for (ch, label) in labels.iter().enumerate() {
                                        ui.selectable_value(&mut pick, ch, label);
                                    }
                                });
                            if pick != current || dialog.channels.is_empty() {
                                dialog.channels = vec![pick];
                            }
                        }
                    }
                    ui.end_row();

                    if dialog.kind != TileKind::Series {
                        ui.label("Input");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut dialog.input, Plane::Filtered, "filtered");
                            ui.add_enabled_ui(self.raw_history_s > 0.0, |ui| {
                                ui.radio_value(&mut dialog.input, Plane::Raw, "raw");
                            });
                        });
                        ui.end_row();
                    }

                    ui.label("Place");
                    ui.vertical(|ui| match &reference {
                        Some(r) => {
                            ui.radio_value(
                                &mut dialog.place,
                                PlaceChoice::RightOfSelected,
                                format!("right of {r}"),
                            );
                            ui.radio_value(
                                &mut dialog.place,
                                PlaceChoice::BelowSelected,
                                format!("below {r}"),
                            );
                            ui.radio_value(
                                &mut dialog.place,
                                PlaceChoice::NewColumn,
                                "new column at the right edge",
                            );
                        }
                        // No tiles yet: the first one fills the canvas.
                        None => {
                            ui.weak("first tile: fills the canvas");
                        }
                    });
                    ui.end_row();
                });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let ready = dialog.pick.is_some()
                    && (dialog.kind == TileKind::Series || !dialog.channels.is_empty());
                if ui.add_enabled(ready, Button::new("Add")).clicked() {
                    let kind = match dialog.kind {
                        TileKind::Series => NewTile::Series,
                        TileKind::Psd => NewTile::Psd(dialog.channels.clone(), dialog.input),
                        TileKind::Tfr => NewTile::Tfr(dialog.channels[0], dialog.input),
                    };
                    add = dialog.pick.clone().map(|p| (p, dialog.place, kind));
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if modal.should_close() || cancel {
            self.add_tile = None;
        }
        if let Some((pick, choice, kind)) = add {
            self.add_tile = None;
            self.last_place = choice;
            let place = self.place_for(choice);
            self.add_tile(pick, place, kind);
        }
    }
}

impl App {
    /// "ECoG-Amp (selected)" / "EEG-64 (last tile)": the tile that
    /// "right of / below" refers to, or `None` without tiles.
    fn reference_name(&self) -> Option<String> {
        let t = self.reference_tile()?;
        let name = self
            .tiles
            .get(&t)
            .and_then(|tile| self.slot(tile.stream()))
            .map_or("tile", |s| s.meta.name.as_str());
        let why = if self.focused == Some(t) {
            "selected"
        } else {
            "last tile"
        };
        Some(format!("{name} ({why})"))
    }
}

fn stream_text(name: &str, channels: usize, rate: f64) -> String {
    format!("{name} ({channels} ch · {})", rate_text(rate))
}

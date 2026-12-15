//! The Playback tab (UI.md §4): open an XDF file, choose its streams and
//! play them. The file is republished as LSL streams by `lslviz-replay`'s
//! player thread, so the Viz tab shows it through the live path.
//!
//! Nothing here blocks: the player indexes the file on its own thread,
//! commands are sent without waiting, and the position and state are read
//! from atomics every frame. The native file dialog runs on a helper
//! thread too (see `file_dialog`).

use std::path::{Path, PathBuf};

use eframe::egui::{self, Button, RichText, Sense, Stroke, TextEdit, Ui, vec2};
use lslviz_lsl::Lsl;
use lslviz_replay::player::SPEED_RANGE;
use lslviz_replay::{Command, Event, FileInfo, Options, Player, State};

use super::file_dialog::{Answer, FileDialog, start_dir};
use super::theme::{ACCENT, OK, WARN};
use super::timeseries::rate_text;

/// Above this speed the field warns about the load (UI.md §4).
const HIGH_LOAD_SPEED: f64 = 2.0;

/// State of the Playback tab.
pub(super) struct PlaybackUi {
    /// The path field.
    path: String,
    player: Option<Player>,
    info: Option<FileInfo>,
    error: Option<String>,
    /// Per stream of the file: republished?
    selected: Vec<bool>,
    speed_text: String,
    /// The speed in effect (the field may hold an invalid edit).
    speed: f64,
    speed_invalid: bool,
    looping: bool,
    /// Add tiles for republished streams (UI.md: auto-add).
    pub auto_add: bool,
    /// Publish the playback-event stream (applies when a file is opened).
    events: bool,
    /// Position under the pointer while dragging on the seek bar.
    seek_drag: Option<f64>,
    /// Source ids that already got a tile in this playback session.
    added: Vec<String>,
    /// New streams may have appeared: the app should look them up.
    pub lookup: bool,
    /// The "Open XDF…" dialog, while it is open.
    dialog: Option<FileDialog>,
    /// Where the dialog starts: the working directory the app was started
    /// in, else the executable's folder (the install directory).
    start_dir: Option<PathBuf>,
}

/// The playback settings a workspace keeps (UI.md §5.3, `playback:`).
#[derive(Clone, Debug, PartialEq)]
pub struct PlaybackPrefs {
    pub last_file: Option<PathBuf>,
    pub speed: f64,
    pub looping: bool,
    pub auto_add: bool,
    pub events: bool,
}

impl PlaybackUi {
    pub fn new() -> PlaybackUi {
        PlaybackUi {
            path: String::new(),
            player: None,
            info: None,
            error: None,
            selected: Vec::new(),
            speed_text: "1.0".into(),
            speed: 1.0,
            speed_invalid: false,
            looping: false,
            auto_add: true,
            events: true,
            seek_drag: None,
            added: Vec::new(),
            lookup: false,
            dialog: None,
            start_dir: start_dir(),
        }
    }

    /// What a workspace remembers of playback.
    pub fn prefs(&self) -> PlaybackPrefs {
        PlaybackPrefs {
            last_file: (!self.path.trim().is_empty()).then(|| PathBuf::from(self.path.trim())),
            speed: self.speed,
            looping: self.looping,
            auto_add: self.auto_add,
            events: self.events,
        }
    }

    /// Restores remembered preferences. The file is only put in the path
    /// field (opening it is the user's choice); a running player keeps its
    /// file but takes the speed and loop setting.
    pub fn restore(&mut self, p: &PlaybackPrefs) {
        if self.player.is_none()
            && let Some(f) = &p.last_file
        {
            self.path = f.display().to_string();
        }
        if let Some(s) = parse_speed(&p.speed.to_string()) {
            self.speed = s;
            self.speed_text = s.to_string();
            self.send(Command::Speed(s));
        }
        self.looping = p.looping;
        self.send(Command::Loop(p.looping));
        self.auto_add = p.auto_add;
        self.events = p.events;
    }

    /// Opens `path` (closing the file played so far).
    pub fn open(&mut self, lsl: &Lsl, path: &Path) {
        self.path = path.display().to_string();
        self.player = None; // its thread closes the old outlets
        self.info = None;
        self.added.clear();
        let options = Options {
            speed: self.speed,
            looping: self.looping,
            events: self.events,
            selected: None,
            autoplay: false,
        };
        match Player::start(lsl, path, options) {
            Ok(p) => {
                self.player = Some(p);
                self.error = None;
            }
            Err(e) => self.error = Some(format!("cannot start the player: {e}")),
        }
    }

    /// Takes the player's and the file dialog's news. Call once per frame.
    pub fn poll(&mut self, lsl: Option<&Lsl>) {
        self.poll_dialog(lsl);
        let Some(p) = &self.player else { return };
        match p.poll_event() {
            Some(Event::Opened(info)) => {
                self.selected = vec![true; info.streams.len()];
                self.info = Some(info);
                self.lookup = true; // its outlets exist now
            }
            Some(Event::Failed(e)) => {
                self.error = Some(e);
                self.player = None;
            }
            None => {}
        }
    }

    fn poll_dialog(&mut self, lsl: Option<&Lsl>) {
        let Some(d) = &self.dialog else { return };
        match d.poll() {
            Answer::Waiting => {}
            Answer::Done(picked) => {
                self.dialog = None;
                if let (Some(path), Some(lsl)) = (picked, lsl) {
                    self.open(lsl, &path);
                } // `None`: cancelled
            }
            Answer::Failed => {
                self.dialog = None;
                self.error = Some("the file dialog failed; type the path instead".into());
            }
        }
    }

    fn browse(&mut self, ctx: &egui::Context) {
        let filter = ("XDF recordings", &["xdf"][..]);
        let title = "Open an XDF recording";
        match FileDialog::open(ctx, title, filter, self.start_dir.as_deref()) {
            Ok(d) => self.dialog = Some(d),
            Err(e) => self.error = Some(format!("cannot open the file dialog: {e}")),
        }
    }

    fn state(&self) -> Option<State> {
        self.player.as_ref().map(|p| p.status().state())
    }

    /// Something on screen changes by itself (opening, the position moving).
    pub fn animating(&self) -> bool {
        matches!(self.state(), Some(State::Opening | State::Playing))
    }

    /// Republished streams that should get a tile but have none yet.
    pub fn awaiting(&self) -> bool {
        self.auto_add
            && self.info.as_ref().is_some_and(|info| {
                info.streams.iter().zip(&self.selected).any(|(s, &on)| {
                    on && s.nominal_srate > 0.0
                        && s.format != "string"
                        && !self.added.contains(&s.source_id)
                })
            })
    }

    /// The file's streams that are republished: (name, type) each.
    pub fn republished(&self) -> impl Iterator<Item = (&str, &str)> {
        self.info.iter().flat_map(|info| {
            info.streams
                .iter()
                .zip(&self.selected)
                .filter(|&(_, &on)| on)
                .map(|(s, _)| (s.name.as_str(), s.stream_type.as_str()))
        })
    }

    /// Whether auto-add made (or declined) a tile for this source id.
    pub fn handled(&self, source_id: &str) -> bool {
        self.added.iter().any(|a| a == source_id)
    }

    /// Adds no tiles for this file's republished streams (the workspace on
    /// screen already shows the recording). They stay in the Streams panel.
    pub fn skip_tiles(&mut self) {
        let Some(info) = &self.info else { return };
        for (s, &on) in info.streams.iter().zip(&self.selected) {
            if on && !self.added.contains(&s.source_id) {
                self.added.push(s.source_id.clone());
            }
        }
    }

    /// Should a tile be added for the stream with this source id? Marks it
    /// as added, so a tile closed by the user stays closed.
    pub fn take_tile(&mut self, source_id: &str) -> bool {
        let wanted = self.auto_add
            && self.info.as_ref().is_some_and(|info| {
                info.streams
                    .iter()
                    .zip(&self.selected)
                    .any(|(s, &on)| on && s.source_id == source_id)
            })
            && !self.added.iter().any(|a| a == source_id);
        if wanted {
            self.added.push(source_id.to_string());
        }
        wanted
    }

    fn send(&mut self, c: Command) {
        if matches!(c, Command::Play | Command::Select(_)) {
            self.lookup = true;
        }
        if let Some(p) = &self.player {
            p.send(c);
        }
    }

    fn toggle_play(&mut self) {
        match self.state() {
            Some(State::Playing) => self.send(Command::Pause),
            Some(_) => self.send(Command::Play),
            None => {}
        }
    }

    // ------------------------------------------------------------------
    // Drawing
    // ------------------------------------------------------------------

    /// The file line (top bar of the tab).
    pub fn file_bar(&mut self, ui: &mut Ui, lsl: Option<&Lsl>) {
        ui.horizontal(|ui| {
            let choosing = self.dialog.is_some();
            let browse = ui
                .add_enabled(lsl.is_some() && !choosing, Button::new("Open XDF…"))
                .on_hover_text("choose a recording (or drop one onto the window)")
                .on_disabled_hover_text(if choosing {
                    "the file dialog is open"
                } else {
                    "needs liblsl"
                });
            if browse.clicked() {
                self.browse(ui.ctx());
            }
            let field = ui.add(
                TextEdit::singleline(&mut self.path)
                    .hint_text("path to a .xdf file, or drop one onto the window")
                    .desired_width(420.0),
            );
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let open = ui
                .add_enabled(
                    lsl.is_some() && !self.path.trim().is_empty(),
                    Button::new("Open"),
                )
                .on_disabled_hover_text("needs liblsl and a path");
            if (open.clicked() || enter)
                && let Some(lsl) = lsl
            {
                let path = PathBuf::from(self.path.trim());
                self.open(lsl, &path);
            }
            ui.add_enabled(false, Button::new("Recent ▾"))
                .on_disabled_hover_text("recent files arrive with settings.yaml");
            ui.separator();
            let dark = ui.visuals().dark_mode;
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            } else if let Some(info) = &self.info {
                let name = info
                    .path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                ui.label(format!(
                    "{name} · {} · {} · {} streams",
                    size_text(info.size),
                    clock_text(info.duration),
                    info.streams.len()
                ));
                ui.colored_label(OK.get(dark), "indexed ✓");
            } else if self.player.is_some() {
                ui.spinner();
                ui.weak("indexing…");
            } else {
                ui.weak("No file open.");
            }
        });
    }

    /// The tab's body: streams, transport, options.
    pub fn tab(&mut self, ui: &mut Ui) {
        egui::Frame::group(ui.style())
            .fill(ui.visuals().panel_fill)
            .inner_margin(16.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.info.is_none() {
                    ui.weak(
                        "Open an XDF file: its streams are republished as LSL streams, so \
                         the Viz tab shows them through the same path as live data.",
                    );
                    ui.add_space(12.0);
                }
                self.streams(ui);
                ui.add_space(12.0);
                ui.separator();
                self.transport(ui);
                ui.add_space(12.0);
                ui.separator();
                self.options(ui);
            });
    }

    fn streams(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("STREAMS IN FILE").small().strong());
        let Some(info) = &self.info else {
            ui.weak("—");
            return;
        };
        let mut changed = false;
        let all = self.selected.iter().all(|on| *on);
        let none = !self.selected.iter().any(|on| *on);
        ui.horizontal(|ui| {
            if ui.add_enabled(!all, Button::new("Select all")).clicked() {
                self.selected.fill(true);
                changed = true;
            }
            if ui.add_enabled(!none, Button::new("Deselect all")).clicked() {
                self.selected.fill(false);
                changed = true;
            }
            let n = self.selected.iter().filter(|on| **on).count();
            ui.weak(format!("{n} of {} republished", self.selected.len()));
        });
        egui::Grid::new("playback-streams")
            .striped(true)
            .spacing([16.0, 4.0])
            .show(ui, |ui| {
                for h in [
                    "",
                    "name",
                    "type",
                    "channels",
                    "rate",
                    "format",
                    "length",
                    "republished as",
                ] {
                    ui.weak(h);
                }
                ui.end_row();
                for (s, on) in info.streams.iter().zip(&mut self.selected) {
                    changed |= ui.checkbox(on, "").changed();
                    ui.label(&s.name);
                    ui.label(&s.stream_type);
                    ui.label(format!("{} ch", s.channel_count));
                    ui.label(if s.nominal_srate > 0.0 {
                        rate_text(s.nominal_srate)
                    } else {
                        "irregular".into()
                    });
                    ui.label(s.format);
                    ui.label(clock_text(s.duration));
                    if *on {
                        ui.monospace(&s.source_id);
                    } else {
                        ui.weak("—");
                    }
                    ui.end_row();
                }
            });
        if changed {
            let streams = self
                .selected
                .iter()
                .enumerate()
                .filter(|(_, on)| **on)
                .map(|(i, _)| i)
                .collect();
            self.send(Command::Select(streams));
        }
    }

    fn transport(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("TRANSPORT").small().strong());
        let state = self.state();
        let ready = self.info.is_some();
        let (position, duration) = match (&self.player, &self.info) {
            (Some(p), Some(info)) => (p.status().position(), info.duration),
            _ => (0.0, 0.0),
        };
        ui.add_enabled_ui(ready, |ui| {
            ui.horizontal(|ui| {
                if ui.button("|◀").on_hover_text("back to the start").clicked() {
                    self.send(Command::Seek(0.0));
                }
                let playing = state == Some(State::Playing);
                if ui
                    .button(if playing { "❚❚ Pause" } else { "▶ Play" })
                    .clicked()
                {
                    self.toggle_play();
                }
                if ui
                    .button("■")
                    .on_hover_text("stop: pause and go back to the start")
                    .clicked()
                {
                    self.send(Command::Stop);
                }
                ui.add_space(12.0);
                self.speed_field(ui);
                if ui.checkbox(&mut self.looping, "Loop").changed() {
                    let on = self.looping;
                    self.send(Command::Loop(on));
                }
                ui.add_space(12.0);
                let shown = self.seek_drag.unwrap_or(position);
                ui.monospace(format!("{} / {}", clock_text(shown), clock_text(duration)));
                if state == Some(State::Ended) {
                    ui.weak("end");
                }
            });
            self.seek_bar(ui, position, duration);
        });
    }

    /// Free decimal input (a comma works too), applied on Enter or when the
    /// field loses focus; an invalid value keeps the previous speed.
    fn speed_field(&mut self, ui: &mut Ui) {
        ui.label("Playback speed");
        let mut edit = TextEdit::singleline(&mut self.speed_text).desired_width(48.0);
        if self.speed_invalid {
            edit = edit.text_color(ui.visuals().error_fg_color);
        }
        let r = ui.add(edit);
        ui.label("×");
        if r.lost_focus() {
            match parse_speed(&self.speed_text) {
                Some(s) => {
                    self.speed_invalid = false;
                    if s != self.speed {
                        self.speed = s;
                        self.send(Command::Speed(s));
                    }
                }
                None => self.speed_invalid = true,
            }
        }
        if self.speed_invalid {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("a number above 0, up to {}", SPEED_RANGE.1),
            );
        } else if self.speed > HIGH_LOAD_SPEED {
            let rate = self.republished_rate() * self.speed;
            ui.colored_label(
                WARN.get(ui.visuals().dark_mode),
                format!("{:.1}× → {:.1} MS/s, high load", self.speed, rate / 1e6),
            )
            .on_hover_text(
                "The republished data rate grows with the speed: ingest and LSL then use \
                 more CPU than the light-footprint budget.",
            );
        }
    }

    /// Values per second of the selected streams at 1×.
    fn republished_rate(&self) -> f64 {
        self.info.as_ref().map_or(0.0, |info| {
            info.streams
                .iter()
                .zip(&self.selected)
                .filter(|(_, on)| **on)
                .map(|(s, _)| s.channel_count as f64 * s.nominal_srate)
                .sum()
        })
    }

    /// A track with the played part, a knob, and the file's marker events
    /// as ticks below (hover: label). Click or drag to seek.
    fn seek_bar(&mut self, ui: &mut Ui, position: f64, duration: f64) {
        let dark = ui.visuals().dark_mode;
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click_and_drag());
        let x_of =
            |p: f64| rect.left() + (p / duration.max(1e-9)).clamp(0.0, 1.0) as f32 * rect.width();
        let p_of =
            |x: f32| f64::from(((x - rect.left()) / rect.width()).clamp(0.0, 1.0)) * duration;
        let painter = ui.painter_at(rect.expand(8.0));
        let track = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 6.0),
            egui::pos2(rect.right(), rect.top() + 12.0),
        );
        let weak = ui.visuals().widgets.inactive.bg_fill;
        painter.rect_filled(track, 3.0, weak);
        let shown = self.seek_drag.unwrap_or(position);
        let played = egui::Rect::from_min_max(track.min, egui::pos2(x_of(shown), track.max.y));
        painter.rect_filled(played, 3.0, ACCENT.get(dark));
        painter.circle_filled(
            egui::pos2(x_of(shown), track.center().y),
            6.0,
            ACCENT.get(dark),
        );

        // Marker ticks, at most one per pixel column.
        let ticks_y = (track.bottom() + 4.0, rect.bottom() - 2.0);
        let tick_colour = ui.visuals().weak_text_color();
        let mut last_px = i64::MIN;
        let markers = self.info.as_ref().map_or(&[][..], |i| &i.markers[..]);
        for (p, _) in markers {
            let x = x_of(*p);
            if x.round() as i64 != last_px {
                last_px = x.round() as i64;
                painter.line_segment(
                    [egui::pos2(x, ticks_y.0), egui::pos2(x, ticks_y.1)],
                    Stroke::new(1.0, tick_colour),
                );
            }
        }
        if let Some(pointer) = resp.hover_pos()
            && pointer.y > track.bottom()
            && !markers.is_empty()
        {
            // The marker nearest to the pointer (they are sorted by time).
            let p = p_of(pointer.x);
            let i = markers.partition_point(|m| m.0 < p);
            let nearest = [i.saturating_sub(1), i.min(markers.len() - 1)]
                .into_iter()
                .min_by(|&a, &b| {
                    (markers[a].0 - p)
                        .abs()
                        .total_cmp(&(markers[b].0 - p).abs())
                });
            if let Some(k) = nearest
                && (x_of(markers[k].0) - pointer.x).abs() <= 4.0
            {
                let (t, label) = &markers[k];
                let text = format!("{label}  ({})", clock_text(*t));
                resp.clone().on_hover_text_at_pointer(text);
            }
        }

        if let Some(pointer) = resp.interact_pointer_pos() {
            self.seek_drag = Some(p_of(pointer.x));
        }
        if (resp.drag_stopped() || resp.clicked())
            && let Some(p) = self.seek_drag.take()
        {
            self.send(Command::Seek(p));
        }
    }

    fn options(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("OPTIONS").small().strong());
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.auto_add,
                "Show republished streams in Viz (auto-add tiles)",
            )
            .on_hover_text(
                "Not when the canvas already shows one of the file's streams \
                 (e.g. from a workspace): the others then stay in the Streams panel",
            );
            ui.checkbox(&mut self.events, "Publish playback events")
                .on_hover_text(
                    "a marker stream with play, pause, seek, …; applies to the next file opened",
                );
        });
        if let Some(p) = &self.player {
            let (with, outlets) = p.status().consumers();
            let dark = ui.visuals().dark_mode;
            ui.horizontal(|ui| {
                ui.label(RichText::new("OUTLETS").small().strong());
                let colour = if with > 0 {
                    OK.get(dark)
                } else {
                    ui.visuals().weak_text_color()
                };
                ui.colored_label(colour, "●");
                ui.label(format!(
                    "{with} of {outlets} republished streams have consumers"
                ));
            });
        }
    }

    /// The status bar's mini transport (also visible in the Viz tab).
    pub fn mini_transport(&mut self, ui: &mut Ui) {
        let Some(state) = self.state() else {
            ui.weak("playback –");
            return;
        };
        let position = self.player.as_ref().map_or(0.0, |p| p.status().position());
        let colour = match state {
            State::Playing => OK.get(ui.visuals().dark_mode),
            _ => ui.visuals().weak_text_color(),
        };
        // Right-to-left layout: added in reverse order.
        ui.colored_label(colour, format!("{}× {}", self.speed, clock_text(position)));
        if self.info.is_some() {
            let label = if state == State::Playing {
                "❚❚"
            } else {
                "▶"
            };
            if ui
                .small_button(label)
                .on_hover_text("play / pause the XDF file")
                .clicked()
            {
                self.toggle_play();
            }
        }
    }
}

/// A speed typed by the user, if valid: `1.5`, `0,37`.
fn parse_speed(text: &str) -> Option<f64> {
    let s: f64 = text.trim().replace(',', ".").parse().ok()?;
    (s.is_finite() && s > 0.0 && s <= SPEED_RANGE.1).then(|| s.max(SPEED_RANGE.0))
}

/// `mm:ss.s`, or `h:mm:ss` from an hour on.
fn clock_text(s: f64) -> String {
    // Whole tenths first, so 59.96 s reads 01:00.0, not 00:60.0.
    let tenths = (s.max(0.0) * 10.0).round() as u64;
    let t = tenths / 10;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{:02}:{:02}.{}", t / 60, t % 60, tenths % 10)
    }
}

fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else {
        format!("{:.0} MB", b / 1e6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_accept_decimal_commas_and_reject_nonsense() {
        assert_eq!(parse_speed("1.5"), Some(1.5));
        assert_eq!(parse_speed(" 0,37 "), Some(0.37));
        assert_eq!(parse_speed("16"), Some(16.0));
        for bad in ["", "0", "-1", "abc", "16.5", "inf", "NaN"] {
            assert_eq!(parse_speed(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn clock_text_switches_to_hours() {
        assert_eq!(clock_text(0.0), "00:00.0");
        assert_eq!(clock_text(192.4), "03:12.4");
        assert_eq!(clock_text(59.96), "01:00.0");
        assert_eq!(clock_text(3725.0), "1:02:05");
    }
}

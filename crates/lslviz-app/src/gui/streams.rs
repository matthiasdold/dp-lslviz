//! The streams the window shows: one [`Slot`] per stream that at least one
//! tile uses. A slot outlives connection problems: it keeps its settings
//! (hidden channels, …) while the stream is gone and reconnects when
//! discovery finds it again. It is dropped with its last tile, which stops
//! that stream's ingest thread.

use std::sync::atomic::Ordering;

use lslviz_dsp::{Chain, FilterSpec, Notch};

use crate::discovery::Found;
use crate::ingest::{StreamMeta, Subscription};
use crate::markers::MarkerSubscription;

/// Whether `found` is the stream described by `known`: name + type, and the
/// source id if the stream has one (UI.md §5.2), and the channel count.
fn same_stream(known: &StreamMeta, found: &Found) -> bool {
    let (a, b) = (known, &found.meta);
    a.name == b.name
        && a.stream_type == b.stream_type
        && (a.source_id.is_empty() || a.source_id == b.source_id)
        && a.channels == b.channels
}

/// Slots are referred to by a number that never changes.
pub type StreamId = u32;

/// What the tile header and the Streams panel show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Not subscribed (stream not found yet, or the subscription failed).
    Waiting,
    /// Subscribed, but the source stopped sending; liblsl reconnects.
    Lost,
    Live,
}

pub struct Slot {
    pub id: StreamId,
    /// Last known metadata; also how the slot recognises its stream again
    /// (name + type, and source id if the stream has one; UI.md §5.2).
    pub meta: StreamMeta,
    pub sub: Option<Subscription>,
    /// Why the last subscription ended, if it failed.
    pub error: Option<String>,
    /// Channel names: from the stream metadata once the ingest thread has
    /// it, numbered (`Ch01`, …) until then or if the stream has none.
    pub labels: Vec<String>,
    /// Group index per channel and the group names (for "by group"
    /// colouring and the Streams panel): the channel type from the metadata
    /// if channels differ in type, otherwise the label's letter prefix
    /// (sEEG shafts `A1 A2 … B1 …`).
    pub group: Vec<usize>,
    pub group_names: Vec<String>,
    labels_from_metadata: bool,
    /// Hidden per stream, not per tile (U2): every tile of the stream hides
    /// the channel.
    hidden: Vec<bool>,
    /// The channels shown, in order (derived from `hidden`).
    visible: Vec<usize>,
    /// The Filters panel's controls for this stream.
    pub filter_ui: FilterUi,
    /// Filters of this stream (kept while it is gone, applied again when
    /// it reconnects).
    pub filters: FilterSpec,
    /// Why the filters can't be applied, if they can't.
    pub filter_error: Option<String>,
    /// Changed, not yet handed to the ingest thread (its queue was full).
    pub filters_pending: bool,
}

impl Slot {
    pub fn new(id: StreamId, meta: StreamMeta) -> Slot {
        let n = meta.channels;
        let mut slot = Slot {
            id,
            meta,
            sub: None,
            error: None,
            labels: numbered(n),
            group: vec![0; n],
            group_names: vec![String::new()],
            labels_from_metadata: false,
            hidden: vec![false; n],
            visible: Vec::new(),
            filter_ui: FilterUi::default(),
            filters: FilterSpec::default(),
            filter_error: None,
            filters_pending: false,
        };
        slot.update_visible();
        slot
    }

    /// Takes the Filters panel's controls as the new filters (`mains_hz`
    /// for the notch). Checked here, so errors show at once; handed to the
    /// ingest thread by [`Slot::apply_filters`].
    pub fn commit_filters(&mut self, mains_hz: f64) {
        let spec = self.filter_ui.spec(mains_hz);
        // Building a chain is the check (UI thread, so allocating is fine).
        self.filter_error = Chain::new(&spec, self.meta.rate, self.meta.channels)
            .err()
            .map(|e| e.to_string());
        if self.filter_error.is_none() && spec != self.filters {
            self.filters = spec;
            self.filters_pending = true;
        }
    }

    /// Hands changed filters to the ingest thread. Call every frame; does
    /// nothing unless something changed. (Without a subscription, the
    /// filters are passed when it starts.)
    pub fn apply_filters(&mut self) {
        if !self.filters_pending {
            return;
        }
        let Some(sub) = &self.sub else {
            self.filters_pending = false;
            return;
        };
        match sub.set_filters(&self.filters) {
            Ok(true) => self.filters_pending = false,
            Ok(false) => {} // queue full: next frame
            Err(e) => {
                self.filters_pending = false;
                self.filter_error = Some(e.to_string());
            }
        }
    }

    /// Excludes channel `ch` from CAR, or includes it again.
    pub fn toggle_car_exclusion(&mut self, ch: usize, mains_hz: f64) {
        let ex = &mut self.filter_ui.car_exclude;
        // `binary_search` on the sorted list: `Ok(i)` if present at `i`,
        // `Err(i)` where it would go.
        match ex.binary_search(&ch) {
            Ok(i) => {
                ex.remove(i);
            }
            Err(i) => ex.insert(i, ch),
        }
        self.commit_filters(mains_hz);
    }

    /// A filter change is re-filtering the history right now.
    pub fn refiltering(&self) -> bool {
        self.filters_pending
            || self
                .sub
                .as_ref()
                .is_some_and(|s| s.stats.refiltering.load(Ordering::Relaxed))
    }

    /// Whether `found` is this slot's stream.
    pub fn matches(&self, found: &Found) -> bool {
        same_stream(&self.meta, found)
    }

    pub fn status(&self) -> Status {
        match &self.sub {
            None => Status::Waiting,
            Some(s) if s.stats.lost.load(Ordering::Relaxed) => Status::Lost,
            Some(_) => Status::Live,
        }
    }

    /// Takes the channel metadata once the ingest thread has published it.
    /// Cheap enough to call every frame (one atomic load until it arrives).
    pub fn poll_channels(&mut self) {
        if self.labels_from_metadata {
            return;
        }
        let Some(descs) = self.sub.as_ref().and_then(|s| s.channels.get()) else {
            return;
        };
        self.labels_from_metadata = true;
        let n = self.meta.channels;
        if descs.len() == n {
            for (l, d) in self.labels.iter_mut().zip(descs) {
                if !d.label.trim().is_empty() {
                    l.clone_from(&d.label);
                }
            }
        }
        let types: Vec<&str> = if descs.len() == n {
            descs.iter().map(|d| d.kind.trim()).collect()
        } else {
            Vec::new()
        };
        (self.group, self.group_names) = groups(&self.labels, &types);
    }

    pub fn is_hidden(&self, ch: usize) -> bool {
        self.hidden.get(ch).copied().unwrap_or(false)
    }

    pub fn set_hidden(&mut self, ch: usize, hidden: bool) {
        if let Some(h) = self.hidden.get_mut(ch) {
            *h = hidden;
            self.update_visible();
        }
    }

    /// Applies `f(channel, hidden) -> hidden` to every channel.
    pub fn update_hidden(&mut self, mut f: impl FnMut(usize, bool) -> bool) {
        for (ch, h) in self.hidden.iter_mut().enumerate() {
            *h = f(ch, *h);
        }
        self.update_visible();
    }

    /// The channels shown, in order.
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    fn update_visible(&mut self) {
        self.visible.clear();
        self.visible
            .extend((0..self.hidden.len()).filter(|&ch| !self.hidden[ch]));
    }
}

/// Group index per channel, and the group names: by channel type if the
/// types differ, otherwise by label prefix.
fn groups(labels: &[String], types: &[&str]) -> (Vec<usize>, Vec<String>) {
    let by_type = types.len() == labels.len() && types.iter().any(|t| *t != types[0]);
    let mut names: Vec<String> = Vec::new();
    let group = (0..labels.len())
        .map(|i| {
            let key = if by_type {
                types[i]
            } else {
                prefix(&labels[i])
            };
            match names.iter().position(|k| k == key) {
                Some(g) => g,
                None => {
                    names.push(key.to_string());
                    names.len() - 1
                }
            }
        })
        .collect();
    (group, names)
}

/// `Ch01`, `Ch02`, … with as many digits as the largest number needs.
fn numbered(n: usize) -> Vec<String> {
    let width = n.max(1).to_string().len().max(2);
    (1..=n).map(|i| format!("Ch{i:0width$}")).collect()
}

/// The leading letters of a label: `A12` → `A`, `Fp1` → `Fp`, `12` → ``.
fn prefix(label: &str) -> &str {
    let end = label
        .find(|c: char| !c.is_alphabetic())
        .unwrap_or(label.len());
    &label[..end]
}

/// The Filters panel's controls for one stream. The frequencies are kept
/// while a filter is switched off, so switching it on again restores them.
#[derive(Clone, Debug)]
pub struct FilterUi {
    pub car: bool,
    pub high_pass: bool,
    pub high_pass_hz: f64,
    pub low_pass: bool,
    pub low_pass_hz: f64,
    pub notch: bool,
    /// Channels left out of the common average, sorted.
    pub car_exclude: Vec<usize>,
}

impl Default for FilterUi {
    fn default() -> Self {
        FilterUi {
            car: false,
            high_pass: false,
            high_pass_hz: 1.0,
            low_pass: false,
            low_pass_hz: 100.0,
            notch: false,
            car_exclude: Vec::new(),
        }
    }
}

impl FilterUi {
    pub fn spec(&self, mains_hz: f64) -> FilterSpec {
        FilterSpec {
            car: self.car,
            car_exclude: self.car_exclude.clone(),
            high_pass_hz: self.high_pass.then_some(self.high_pass_hz),
            low_pass_hz: self.low_pass.then_some(self.low_pass_hz),
            notch: self.notch.then(|| Notch::new(mains_hz)),
        }
    }
}

/// A marker stream. Subscribed as soon as discovery finds it (markers cost
/// almost nothing) and shown in every time-series tile (decision U4), unless
/// switched off here or in the Display panel.
pub struct MarkerSlot {
    pub meta: StreamMeta,
    pub sub: Option<MarkerSubscription>,
    pub error: Option<String>,
    /// Drawn in the tiles.
    pub shown: bool,
}

impl MarkerSlot {
    pub fn new(meta: StreamMeta) -> MarkerSlot {
        MarkerSlot {
            meta,
            sub: None,
            error: None,
            shown: true,
        }
    }

    pub fn matches(&self, found: &Found) -> bool {
        same_stream(&self.meta, found)
    }

    pub fn status(&self) -> Status {
        match &self.sub {
            None => Status::Waiting,
            Some(s) if s.lost.load(Ordering::Relaxed) => Status::Lost,
            Some(_) => Status::Live,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(channels: usize) -> StreamMeta {
        StreamMeta {
            name: "EEG".into(),
            stream_type: "EEG".into(),
            channels,
            rate: 1000.0,
            hostname: "host".into(),
            source_id: String::new(),
            uid: "uid".into(),
        }
    }

    #[test]
    fn numbering_and_prefixes() {
        assert_eq!(numbered(3), ["Ch01", "Ch02", "Ch03"]);
        assert_eq!(numbered(100)[99], "Ch100");
        assert_eq!(numbered(100)[0], "Ch001");
        assert_eq!(prefix("A12"), "A");
        assert_eq!(prefix("Fp1"), "Fp");
        assert_eq!(prefix("12"), "");
    }

    #[test]
    fn grouping_by_type_or_prefix() {
        let labels: Vec<String> = ["A1", "A2", "B1", "Fp1"].map(String::from).into();
        let (g, names) = groups(&labels, &["EEG"; 4]);
        assert_eq!(g, [0, 0, 1, 2], "same type everywhere: by prefix");
        assert_eq!(names, ["A", "B", "Fp"]);
        let (g, names) = groups(&labels, &["EEG", "EMG", "EEG", "EOG"]);
        assert_eq!(g, [0, 1, 0, 2]);
        assert_eq!(names, ["EEG", "EMG", "EOG"]);
        let (g, _) = groups(&labels, &[]);
        assert_eq!(g, [0, 0, 1, 2], "no metadata: by prefix");
    }

    #[test]
    fn hiding_channels_updates_the_visible_list() {
        let mut s = Slot::new(1, meta(5));
        assert_eq!(s.visible(), [0, 1, 2, 3, 4]);
        s.set_hidden(1, true);
        s.set_hidden(9, true); // out of range: ignored
        assert_eq!(s.visible(), [0, 2, 3, 4]);
        assert!(s.is_hidden(1));
        s.update_hidden(|_, h| !h); // invert
        assert_eq!(s.visible(), [1]);
        assert_eq!(s.status(), Status::Waiting);
    }
}

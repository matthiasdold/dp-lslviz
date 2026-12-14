//! The streams the window shows: one [`Slot`] per stream that at least one
//! tile uses. A slot outlives connection problems: it keeps its settings
//! (hidden channels, …) while the stream is gone and reconnects when
//! discovery finds it again. It is dropped with its last tile, which stops
//! that stream's ingest thread.

use std::sync::atomic::Ordering;

use crate::discovery::Found;
use crate::ingest::{StreamMeta, Subscription};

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
    /// While frozen: the sample index the view ends at before panning.
    pub frozen_end: Option<u64>,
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
            frozen_end: None,
        };
        slot.update_visible();
        slot
    }

    /// Whether `found` is this slot's stream.
    pub fn matches(&self, found: &Found) -> bool {
        let (a, b) = (&self.meta, &found.meta);
        a.name == b.name
            && a.stream_type == b.stream_type
            && (a.source_id.is_empty() || a.source_id == b.source_id)
            && a.channels == b.channels
    }

    pub fn status(&self) -> Status {
        match &self.sub {
            None => Status::Waiting,
            Some(s) if s.stats.lost.load(Ordering::Relaxed) => Status::Lost,
            Some(_) => Status::Live,
        }
    }

    /// Samples written so far (0 without a subscription).
    pub fn written(&self) -> u64 {
        self.sub.as_ref().map_or(0, |s| s.store.written())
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

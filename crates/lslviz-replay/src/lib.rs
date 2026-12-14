//! XDF playback: republishes the streams of an XDF file as LSL outlets,
//! paced against the clock, so recordings enter the viewer through the same
//! ingest path as live data (AGENTS.md, M8).
//!
//! - [`clock`]: position ↔ wall clock ↔ republished timestamps.
//! - [`source`]: the file's time line and the feeder that hands out the
//!   samples due at a position.
//! - [`player`]: the thread that owns the outlets, and its handle.
//!
//! Republished streams keep their name, type, format, rate and the whole
//! `<desc>` of the recording; only the source id changes, to
//! `dp-lslviz-replay:<file hash>:<stream id>`, so they never collide with
//! the live source they were recorded from.

#![forbid(unsafe_code)]

pub mod clock;
pub mod player;
pub mod source;

pub use clock::PlayClock;
pub use player::{Command, Event, FileInfo, Options, Player, State, Status, StreamSummary};

/// Source ids of republished streams start with this.
pub const SOURCE_PREFIX: &str = "dp-lslviz-replay:";

/// `true` for streams republished by a player (of any process).
pub fn is_replay(source_id: &str) -> bool {
    source_id.starts_with(SOURCE_PREFIX)
}

/// The stream header `xml` with its top-level `<source_id>` set to
/// `source_id` (replaced, or added if missing). `<desc>` is left alone.
pub fn with_source_id(xml: &str, source_id: &str) -> String {
    let element = format!("<source_id>{}</source_id>", escape(source_id));
    let head_end = xml
        .find("<desc")
        .or_else(|| xml.rfind("</info>"))
        .unwrap_or(xml.len());
    let head = &xml[..head_end];
    if let Some(a) = head.find("<source_id") {
        // `<source_id>…</source_id>` or `<source_id/>`: replace the element.
        let rest = &head[a..];
        let len = match (rest.find("</source_id>"), rest.find("/>")) {
            (Some(close), _) => Some(close + "</source_id>".len()),
            (None, Some(slash)) => Some(slash + "/>".len()),
            (None, None) => None,
        };
        if let Some(len) = len {
            return format!("{}{element}{}", &xml[..a], &xml[a + len..]);
        }
    }
    format!("{}{element}{}", &xml[..head_end], &xml[head_end..])
}

/// Escapes text for an XML element.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
#[global_allocator]
static ALLOC: lslviz_testutil::CountingAlloc = lslviz_testutil::CountingAlloc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_id_is_replaced_or_added_outside_desc() {
        let xml = "<info><name>n</name><source_id>amp-1</source_id>\
                   <desc><source_id>keep</source_id></desc></info>";
        assert_eq!(
            with_source_id(xml, "dp-lslviz-replay:ab:1"),
            "<info><name>n</name><source_id>dp-lslviz-replay:ab:1</source_id>\
             <desc><source_id>keep</source_id></desc></info>"
        );
        for xml in [
            "<info><name>n</name><source_id/><desc/></info>",
            "<info><name>n</name><desc/></info>",
        ] {
            assert_eq!(
                with_source_id(xml, "x"),
                "<info><name>n</name><source_id>x</source_id><desc/></info>"
            );
        }
        assert_eq!(
            with_source_id("<info><source_id></source_id></info>", "a&b"),
            "<info><source_id>a&amp;b</source_id></info>"
        );
        assert!(is_replay("dp-lslviz-replay:ab:1") && !is_replay("amp-1"));
    }
}

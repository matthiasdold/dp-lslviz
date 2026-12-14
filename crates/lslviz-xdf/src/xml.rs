//! A deliberately tiny XML reader for LSL stream headers and footers.
//!
//! LSL writes simple, machine-generated XML: one `<info>` element with leaf
//! fields (`<name>`, `<type>`, …) and a `<desc>` subtree for metadata. We only
//! need a handful of leaf values and the channel labels, so a few string
//! searches are enough. This is NOT a general XML parser: no attributes, no
//! CDATA, no comments. It can be replaced by `roxmltree` once dependencies can
//! be downloaded; the public API of the crate wouldn't change.

/// Finds the next element `<tag>…</tag>` (or `<tag/>`) at or after `from`.
///
/// Returns `(inner_start, inner_end, after_end)` as byte offsets into `xml`.
fn find_element(xml: &str, tag: &str, from: usize) -> Option<(usize, usize, usize)> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut pos = from;
    loop {
        let start = pos + xml.get(pos..)?.find(&open)?;
        let after_name = start + open.len();
        // Make sure we matched the whole tag name (`<name` must not match `<names`).
        match xml.as_bytes().get(after_name) {
            Some(b'>') | Some(b'/') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') => {}
            _ => {
                pos = after_name;
                continue;
            }
        }
        let gt = after_name + xml.get(after_name..)?.find('>')?;
        if xml.as_bytes().get(gt.wrapping_sub(1)) == Some(&b'/') {
            return Some((gt + 1, gt + 1, gt + 1)); // empty element `<tag/>`
        }
        let inner_start = gt + 1;
        let inner_end = inner_start + xml.get(inner_start..)?.find(&close)?;
        return Some((inner_start, inner_end, inner_end + close.len()));
    }
}

/// Replaces the five predefined XML entities and numeric character references.
pub(crate) fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=semi]), // unknown entity: keep as is
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Text of a top-level field of an LSL `<info>` block (searched before `<desc>`,
/// so a `<name>` inside the metadata can't be picked up by mistake).
pub(crate) fn top_level_text(xml: &str, tag: &str) -> Option<String> {
    let head = match xml.find("<desc") {
        Some(i) => &xml[..i],
        None => xml,
    };
    let (a, b, _) = find_element(head, tag, 0)?;
    Some(unescape(head[a..b].trim()))
}

/// Labels of `<desc><channels><channel><label>` entries, in order.
/// Channels without a label get an empty string, so indices stay aligned.
pub(crate) fn channel_labels(xml: &str) -> Vec<String> {
    let Some((a, b, _)) = find_element(xml, "channels", 0) else {
        return Vec::new();
    };
    let channels = &xml[a..b];
    let mut labels = Vec::new();
    let mut pos = 0;
    while let Some((ca, cb, after)) = find_element(channels, "channel", pos) {
        let channel = &channels[ca..cb];
        let label = find_element(channel, "label", 0)
            .map(|(la, lb, _)| unescape(channel[la..lb].trim()))
            .unwrap_or_default();
        labels.push(label);
        pos = after;
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = r#"<?xml version="1.0"?>
<info>
	<name>ECoG &amp; EMG</name>
	<type>EEG</type>
	<channel_count>2</channel_count>
	<nominal_srate>22000.000000000000000</nominal_srate>
	<names_extra>no</names_extra>
	<desc>
		<name>not this one</name>
		<channels>
			<channel><label>Ch1</label><unit>uV</unit></channel>
			<channel><unit>uV</unit></channel>
			<channel><label>C&#x33;</label></channel>
		</channels>
	</desc>
</info>"#;

    #[test]
    fn reads_top_level_fields_and_ignores_desc() {
        assert_eq!(top_level_text(INFO, "name").as_deref(), Some("ECoG & EMG"));
        assert_eq!(top_level_text(INFO, "type").as_deref(), Some("EEG"));
        assert_eq!(
            top_level_text(INFO, "nominal_srate").as_deref(),
            Some("22000.000000000000000")
        );
        assert_eq!(top_level_text(INFO, "missing"), None);
    }

    #[test]
    fn whole_tag_names_only() {
        // `<names_extra>` must not be found when asking for `<name>`'s neighbour `<names>`.
        assert_eq!(top_level_text(INFO, "names"), None);
    }

    #[test]
    fn empty_elements_and_labels() {
        assert_eq!(top_level_text("<info><desc /></info>", "desc"), None); // searched before <desc
        assert_eq!(
            top_level_text("<info><v4address /></info>", "v4address").as_deref(),
            Some("")
        );
        assert_eq!(channel_labels(INFO), vec!["Ch1", "", "C3"]);
        assert!(channel_labels("<info><desc /></info>").is_empty());
    }

    #[test]
    fn unescape_keeps_unknown_entities() {
        assert_eq!(unescape("a &lt;b&gt; &unknown; &#65;"), "a <b> &unknown; A");
        assert_eq!(unescape("no entities"), "no entities");
        assert_eq!(unescape("dangling &amp"), "dangling &amp");
    }
}

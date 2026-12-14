//! A minimal XDF writer, for test data generated in code (AGENTS.md: no
//! recorded `.xdf` files in the repository). It writes into memory; save
//! the bytes with `std::fs::write` where a file is needed.
//!
//! It writes what [`crate::XdfFile`] reads: a file header, stream headers,
//! sample chunks (with or without timestamps), clock offsets, boundaries
//! and stream footers. Not meant as a recorder.

use crate::{MAGIC, tag};

/// An XDF file being built in memory.
pub struct XdfWriter {
    bytes: Vec<u8>,
}

impl Default for XdfWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl XdfWriter {
    /// A file with the magic code and a file header.
    pub fn new() -> Self {
        let mut w = XdfWriter {
            bytes: MAGIC.to_vec(),
        };
        w.chunk(
            tag::FILE_HEADER,
            b"<?xml version=\"1.0\"?><info><version>1.0</version></info>",
        );
        w
    }

    /// The file's bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    fn chunk(&mut self, tag: u16, content: &[u8]) {
        let len = content.len() as u64 + 2;
        if len <= 255 {
            self.bytes.push(1);
            self.bytes.push(len as u8);
        } else {
            self.bytes.push(8);
            self.bytes.extend_from_slice(&len.to_le_bytes());
        }
        self.bytes.extend_from_slice(&tag.to_le_bytes());
        self.bytes.extend_from_slice(content);
    }

    /// A stream header. `format` is an XDF/LSL format name (`float32`,
    /// `int16`, `string`, …); `rate` 0 = irregular. `labels` become
    /// `<desc><channels>` entries.
    pub fn stream_header(
        &mut self,
        id: u32,
        name: &str,
        stream_type: &str,
        format: &str,
        rate: f64,
        labels: &[&str],
    ) {
        let channels: String = labels
            .iter()
            .map(|l| format!("<channel><label>{l}</label></channel>"))
            .collect();
        let xml = format!(
            "<?xml version=\"1.0\"?><info><name>{name}</name><type>{stream_type}</type>\
             <channel_count>{}</channel_count><nominal_srate>{rate}</nominal_srate>\
             <channel_format>{format}</channel_format><source_id>src-{id}</source_id>\
             <desc><channels>{channels}</channels></desc></info>",
            labels.len()
        );
        let mut c = id.to_le_bytes().to_vec();
        c.extend_from_slice(xml.as_bytes());
        self.chunk(tag::STREAM_HEADER, &c);
    }

    /// A Samples chunk: per sample a timestamp (`None`: not stored, the
    /// reader deduces it) and its values as little-endian bytes (see
    /// [`values`] and [`strings`]).
    pub fn samples(&mut self, id: u32, samples: &[(Option<f64>, Vec<u8>)]) {
        let mut c = id.to_le_bytes().to_vec();
        c.push(4);
        c.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        for (t, v) in samples {
            match t {
                Some(t) => {
                    c.push(8);
                    c.extend_from_slice(&t.to_le_bytes());
                }
                None => c.push(0),
            }
            c.extend_from_slice(v);
        }
        self.chunk(tag::SAMPLES, &c);
    }

    /// A clock offset measurement of stream `id`.
    pub fn clock_offset(&mut self, id: u32, collection_time: f64, offset: f64) {
        let mut c = id.to_le_bytes().to_vec();
        c.extend_from_slice(&collection_time.to_le_bytes());
        c.extend_from_slice(&offset.to_le_bytes());
        self.chunk(tag::CLOCK_OFFSET, &c);
    }

    /// A boundary chunk.
    pub fn boundary(&mut self) {
        self.chunk(tag::BOUNDARY, &[0x43; 16]);
    }
}

/// One sample's numeric values as little-endian bytes: `values(&[1.0f32,
/// 2.0])`. Works for every type with `to_le_bytes` through the small
/// [`LeBytes`] trait.
pub fn values<T: LeBytes>(vals: &[T]) -> Vec<u8> {
    vals.iter().flat_map(|v| v.le_bytes()).collect()
}

/// One sample of a string stream (one string per channel).
pub fn strings(vals: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in vals {
        out.push(4);
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

/// Numeric types XDF stores: anything with `to_le_bytes`. (A trait so one
/// [`values`] function serves all of them; Python would just call
/// `struct.pack`.)
pub trait LeBytes {
    fn le_bytes(&self) -> Vec<u8>;
}

impl LeBytes for f32 {
    fn le_bytes(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl LeBytes for f64 {
    fn le_bytes(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl LeBytes for i8 {
    fn le_bytes(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl LeBytes for i16 {
    fn le_bytes(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl LeBytes for i32 {
    fn le_bytes(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl LeBytes for i64 {
    fn le_bytes(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SampleBlock, SampleData, XdfFile};

    #[test]
    fn written_files_read_back() {
        let mut w = XdfWriter::new();
        w.stream_header(3, "Sig", "EEG", "int16", 100.0, &["A", "B"]);
        w.stream_header(4, "Mk", "Markers", "string", 0.0, &["m"]);
        w.samples(
            3,
            &[
                (Some(5.0), values(&[1i16, -2])),
                (None, values(&[3i16, -4])),
            ],
        );
        w.samples(4, &[(Some(5.01), strings(&["stim ü"]))]);
        w.clock_offset(3, 5.0, 0.25);
        let path =
            std::env::temp_dir().join(format!("lslviz-xdf-writer-{}.xdf", std::process::id()));
        std::fs::write(&path, w.into_bytes()).expect("write temp file");
        let f = XdfFile::open(&path).expect("open");
        assert_eq!(f.streams.len(), 2);
        let s = f.stream(3).expect("stream 3");
        assert_eq!(s.info.channel_labels, ["A", "B"]);
        assert_eq!(s.clock_offsets.len(), 1);
        let mut r = f.sample_reader().expect("reader");
        let mut b = SampleBlock::new();
        r.read_chunk(&s.info, &s.chunks[0], &mut b).expect("decode");
        assert_eq!(b.timestamps, [5.0, 5.01]);
        assert!(matches!(&b.data, SampleData::Int16(v) if v == &[1, -2, 3, -4]));
        let m = f.stream(4).expect("stream 4");
        r.read_chunk(&m.info, &m.chunks[0], &mut b).expect("decode");
        assert_eq!(b.string(0, 0), Some("stim ü"));
        let _ = std::fs::remove_file(&path);
    }
}

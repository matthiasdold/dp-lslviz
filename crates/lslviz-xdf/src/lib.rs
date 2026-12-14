//! # lslviz-xdf
//!
//! Reading XDF files: a fast index pass over the chunk headers, then decoding of
//! single Samples chunks on demand.
//!
//! ```text
//! XdfFile::open(path)          → streams, their headers/footers, clock offsets
//!                                 and a per-stream chunk index (no sample data)
//! XdfFile::sample_reader()     → SampleReader (owns its own file handle)
//! SampleReader::read_chunk(..) → one chunk, decoded into a reusable SampleBlock
//! ```
//!
//! **Memory footprint:** the whole file is never loaded. The index costs a few
//! dozen bytes per chunk, and decoding reuses one byte buffer and one
//! `SampleBlock`, so after warm-up no allocation happens per chunk.
//!
//! **Why no memory map:** mapping the file would need `unsafe` (the file could
//! change underneath us), and mapped pages count towards the process's memory
//! use. Sequential buffered reads keep the footprint small and bounded, and
//! the OS read-ahead makes them just as fast for the way we read (in order).
//!
//! XDF is little-endian on every platform, so all decoding uses
//! `from_le_bytes`, never native-endian reads.
//!
//! **Dependency rule:** no liblsl and no GUI. Republishing (XDF → LSL outlets)
//! lives in a separate crate that depends on both this one and `lslviz-lsl`.

mod error;
mod format;
mod reader;
pub mod writer;
mod xml;

pub use error::{Result, XdfError};
pub use format::ChannelFormat;
pub use reader::{
    ChunkEntry, ClockFit, ClockOffset, SampleBlock, SampleData, SampleReader, Stream, StreamFooter,
    StreamInfo, XdfFile,
};
pub use writer::XdfWriter;

/// Every XDF file starts with these 4 bytes.
pub const MAGIC: &[u8; 4] = b"XDF:";

/// Chunk tags defined by the XDF specification.
pub mod tag {
    /// File header (XML).
    pub const FILE_HEADER: u16 = 1;
    /// Stream header: stream id + XML.
    pub const STREAM_HEADER: u16 = 2;
    /// Samples: stream id + sample count + samples.
    pub const SAMPLES: u16 = 3;
    /// Clock offset measurement: stream id + collection time + offset.
    pub const CLOCK_OFFSET: u16 = 4;
    /// Boundary marker (16 fixed bytes), used for recovery of damaged files.
    pub const BOUNDARY: u16 = 5;
    /// Stream footer: stream id + XML.
    pub const STREAM_FOOTER: u16 = 6;
}

/// Returns `true` if `bytes` starts with the XDF magic code.
///
/// (Python equivalent: `bytes[:4] == b"XDF:"`. In Rust, `starts_with` works on
/// any slice and can't panic on short input, which slicing `[..4]` would.)
pub fn has_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

// Unit tests live next to the code, in a module that is only compiled for
// `cargo test`. Python analogy: a `test_*.py` file, but inside the module, so it
// can also test private functions.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_xdf_magic() {
        assert!(has_magic(b"XDF:\x01\x02"));
    }

    #[test]
    fn rejects_other_or_short_input() {
        assert!(!has_magic(b"PK\x03\x04"));
        assert!(!has_magic(b"XD"));
        assert!(!has_magic(b""));
    }
}

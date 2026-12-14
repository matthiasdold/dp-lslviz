//! Index pass over an XDF file and on-demand decoding of Samples chunks.
//!
//! XDF layout (all integers little-endian):
//!
//! ```text
//! "XDF:"  then chunks:
//! [NumLengthBytes: u8 = 1|4|8][Length: u8|u32|u64][Tag: u16][content: Length-2 bytes]
//!
//! Samples content:
//! [StreamId: u32][NumSampleBytes: u8][NumSamples: u8|u32|u64]
//! per sample: [TimestampBytes: u8 = 0|8][Timestamp: f64 if 8][values]
//! numeric values: channel_count × value_size bytes
//! string values:  per channel [NumLengthBytes: u8][Length][UTF-8 bytes]
//! ```

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::error::{Result, XdfError};
use crate::format::ChannelFormat;
use crate::{MAGIC, tag, xml};

// ---------------------------------------------------------------------------
// Public data types
// ---------------------------------------------------------------------------

/// The `<info>` block of a stream header, with the fields we use parsed out.
#[derive(Clone, Debug)]
pub struct StreamInfo {
    /// Stream name, e.g. `ECoG-Amp`.
    pub name: String,
    /// Content type, e.g. `EEG` or `Markers`.
    pub stream_type: String,
    /// Number of channels.
    pub channel_count: usize,
    /// Nominal sample rate in Hz; `0.0` means irregular (markers).
    pub nominal_srate: f64,
    /// Value type of every channel.
    pub format: ChannelFormat,
    /// LSL source id (may be empty).
    pub source_id: String,
    /// Host that recorded the stream (may be empty).
    pub hostname: String,
    /// Channel labels from `<desc><channels>`; empty if the header has none.
    pub channel_labels: Vec<String>,
    /// The complete header XML, kept for republishing the metadata unchanged.
    pub xml: String,
}

impl StreamInfo {
    fn from_xml(xml: String, offset: u64) -> Result<Self> {
        let field = |t: &str| xml::top_level_text(&xml, t).unwrap_or_default();
        let format_text = field("channel_format");
        let format =
            ChannelFormat::parse(&format_text).ok_or(XdfError::UnsupportedFormat(format_text))?;
        let channel_count =
            field("channel_count")
                .parse::<usize>()
                .map_err(|_| XdfError::Malformed {
                    offset,
                    what: "stream header without a valid <channel_count>",
                })?;
        // An unparsable rate is treated as irregular rather than as an error:
        // the data can still be shown, only without a nominal rate.
        let nominal_srate = field("nominal_srate").parse::<f64>().unwrap_or(0.0);
        Ok(StreamInfo {
            name: field("name"),
            stream_type: field("type"),
            channel_count,
            nominal_srate: if nominal_srate.is_finite() && nominal_srate > 0.0 {
                nominal_srate
            } else {
                0.0
            },
            format,
            source_id: field("source_id"),
            hostname: field("hostname"),
            channel_labels: xml::channel_labels(&xml),
            xml,
        })
    }

    /// `true` if the stream has a nominal (regular) sample rate.
    pub fn is_regular(&self) -> bool {
        self.nominal_srate > 0.0
    }
}

/// Summary written by the recorder when a stream ends (optional in XDF).
#[derive(Clone, Debug, Default)]
pub struct StreamFooter {
    /// Timestamp of the first sample, as the recorder saw it.
    pub first_timestamp: Option<f64>,
    /// Timestamp of the last sample.
    pub last_timestamp: Option<f64>,
    /// Number of samples the recorder wrote.
    pub sample_count: Option<u64>,
    /// The complete footer XML.
    pub xml: String,
}

/// One clock offset measurement: at `collection_time` (recorder clock), the
/// stream's clock was `offset` seconds behind the recorder's clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockOffset {
    /// When the offset was measured (recorder clock, seconds).
    pub collection_time: f64,
    /// Offset to add to the stream's timestamps (seconds).
    pub offset: f64,
}

/// A linear model of a stream's clock offset, fitted to its [`ClockOffset`]s.
///
/// `corrected(t) = t + offset0 + slope · (t − t0)`. The fit is centred on
/// `t0` (the mean collection time) so that it stays numerically precise even
/// though LSL timestamps are large numbers (seconds since boot).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockFit {
    /// Mean collection time of the measurements.
    pub t0: f64,
    /// Fitted offset at `t0`.
    pub offset0: f64,
    /// Drift of the offset, in seconds per second.
    pub slope: f64,
}

impl ClockFit {
    /// Maps a stream timestamp onto the recorder's clock.
    pub fn apply(&self, t: f64) -> f64 {
        t + self.offset0 + self.slope * (t - self.t0)
    }
}

/// Where one Samples chunk lives in the file. This is all the index keeps: no
/// sample data. About 32 bytes per chunk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChunkEntry {
    /// File offset of the first sample (just after the sample count).
    pub data_offset: u64,
    /// Bytes from `data_offset` to the end of the chunk.
    pub data_len: u64,
    /// Number of samples in the chunk.
    pub n_samples: u32,
    /// Timestamp of the first sample. If the file didn't store one, it is
    /// deduced from the previous chunk and the nominal rate (`None` if even
    /// that is impossible).
    pub first_timestamp: Option<f64>,
}

/// A stream of the file: header, footer, clock offsets and chunk index.
#[derive(Clone, Debug)]
pub struct Stream {
    /// Stream id used inside the file.
    pub id: u32,
    /// Parsed stream header.
    pub info: StreamInfo,
    /// Stream footer, if the recording ended cleanly.
    pub footer: Option<StreamFooter>,
    /// All clock offset measurements, in file order.
    pub clock_offsets: Vec<ClockOffset>,
    /// All Samples chunks, in file order.
    pub chunks: Vec<ChunkEntry>,
    /// Total number of samples over all chunks.
    pub sample_count: u64,
}

impl Stream {
    /// Ordinary least-squares line through the clock offsets (`None` without
    /// any measurement).
    ///
    /// pyxdf additionally detects clock resets and can use a robust
    /// (outlier-resistant) fit; both are possible later improvements.
    pub fn clock_fit(&self) -> Option<ClockFit> {
        let n = self.clock_offsets.len();
        if n == 0 {
            return None;
        }
        let nf = n as f64;
        let t0 = self
            .clock_offsets
            .iter()
            .map(|c| c.collection_time)
            .sum::<f64>()
            / nf;
        let o0 = self.clock_offsets.iter().map(|c| c.offset).sum::<f64>() / nf;
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for c in &self.clock_offsets {
            let dx = c.collection_time - t0;
            sxy += dx * (c.offset - o0);
            sxx += dx * dx;
        }
        let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
        Some(ClockFit {
            t0,
            offset0: o0,
            slope,
        })
    }

    /// Index of the chunk that contains time `t`, by binary search on the
    /// chunks' first timestamps (used for seeking). Returns 0 for times before
    /// the first chunk. Assumes timestamps increase, which LSL guarantees for
    /// a stream.
    pub fn chunk_index_at(&self, t: f64) -> usize {
        // `partition_point` is a binary search: the first index where the
        // predicate turns false. Python analogy: `bisect.bisect_right`.
        self.chunks
            .partition_point(|c| c.first_timestamp.is_some_and(|ft| ft <= t))
            .saturating_sub(1)
    }
}

/// An indexed XDF file. Holds no sample data; see [`SampleReader`].
#[derive(Clone, Debug)]
pub struct XdfFile {
    /// Path the file was opened from.
    pub path: PathBuf,
    /// Size of the file in bytes.
    pub file_len: u64,
    /// The file header XML.
    pub header_xml: String,
    /// Streams in the order their headers appear.
    pub streams: Vec<Stream>,
    /// If the file is truncated or damaged, the offset where indexing stopped.
    /// Everything before it is usable.
    pub damaged_at: Option<u64>,
    /// Chunks that referred to a stream without a header (skipped).
    pub orphan_chunks: u64,
}

impl XdfFile {
    /// Opens and indexes an XDF file. Reads only chunk headers, clock
    /// offsets and XML, and seeks over sample data.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        let file_len = file.metadata()?.len();
        // 64 KiB of buffering: enough to read every small chunk (clock
        // offsets, headers, small marker chunks) in one system call, without
        // reading far into the large sample chunks we skip anyway.
        let index = build_index(BufReader::with_capacity(64 * 1024, file), file_len)?;
        Ok(XdfFile {
            path,
            file_len,
            header_xml: index.header_xml,
            streams: index.streams,
            damaged_at: index.damaged_at,
            orphan_chunks: index.orphan_chunks,
        })
    }

    /// The stream with file-internal id `id`.
    pub fn stream(&self, id: u32) -> Option<&Stream> {
        self.streams.iter().find(|s| s.id == id)
    }

    /// Opens a second handle on the file for decoding sample chunks. Each
    /// thread that decodes (e.g. the republisher) owns its own reader.
    pub fn sample_reader(&self) -> Result<SampleReader<File>> {
        Ok(SampleReader::new(File::open(&self.path)?))
    }
}

// ---------------------------------------------------------------------------
// Index pass
// ---------------------------------------------------------------------------

/// The result of [`build_index`], before it is wrapped into an [`XdfFile`].
pub(crate) struct Index {
    pub header_xml: String,
    pub streams: Vec<Stream>,
    pub damaged_at: Option<u64>,
    pub orphan_chunks: u64,
}

/// A reader that remembers its byte position, so we never have to ask the OS
/// (`stream_position` would be a system call per chunk).
///
/// Generics: `R: Read + Seek` means "any type that can read and seek". It is
/// a `File` in the app and an in-memory `Cursor<Vec<u8>>` in the tests.
/// Python analogy: duck typing, but checked at compile time, and the compiler
/// generates a specialised copy for each concrete type (no runtime cost).
struct Pos<R> {
    r: R,
    pos: u64,
}

impl<R: Read + Seek> Pos<R> {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0u8; N];
        self.r.read_exact(&mut b)?;
        self.pos += N as u64;
        Ok(b)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.bytes()?))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn f64(&mut self) -> io::Result<f64> {
        Ok(f64::from_le_bytes(self.bytes()?))
    }
    /// `[NumBytes: u8 = 1|4|8][value]`. `None` for an invalid width.
    fn varlen(&mut self) -> io::Result<Option<u64>> {
        Ok(match self.u8()? {
            1 => Some(u64::from(self.u8()?)),
            4 => Some(u64::from(self.u32()?)),
            8 => Some(u64::from_le_bytes(self.bytes()?)),
            _ => None,
        })
    }
    fn string(&mut self, len: u64) -> io::Result<String> {
        let mut buf = vec![0u8; len as usize];
        self.r.read_exact(&mut buf)?;
        self.pos += len;
        // XDF XML is UTF-8; a broken byte must not make the file unreadable.
        Ok(String::from_utf8(buf)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
    fn skip_to(&mut self, target: u64) -> io::Result<()> {
        if target != self.pos {
            // `seek_relative` on a BufReader keeps the buffer when the target
            // is inside it (no system call); otherwise it is an ordinary seek.
            let delta = i64::try_from(target).map_err(io::Error::other)?
                - i64::try_from(self.pos).map_err(io::Error::other)?;
            self.r.seek_relative(delta)?;
            self.pos = target;
        }
        Ok(())
    }
}

/// What a single chunk turned out to be, after its header was read.
enum Step {
    Continue,
    Damaged,
}

/// Walks all chunks once. `file_len` lets us detect a truncated last chunk
/// without reading it.
pub(crate) fn build_index<R: Read + Seek>(reader: R, file_len: u64) -> Result<Index> {
    let mut p = Pos { r: reader, pos: 0 };
    match p.bytes::<4>() {
        Ok(m) if &m == MAGIC => {}
        Ok(_) => return Err(XdfError::NotXdf),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(XdfError::NotXdf),
        Err(e) => return Err(e.into()),
    }

    let mut index = Index {
        header_xml: String::new(),
        streams: Vec::new(),
        damaged_at: None,
        orphan_chunks: 0,
    };

    while p.pos < file_len {
        let chunk_start = p.pos;
        match index_one_chunk(&mut p, file_len, &mut index) {
            Ok(Step::Continue) => {}
            Ok(Step::Damaged) => {
                index.damaged_at = Some(chunk_start);
                break;
            }
            // A read that hits the end of the file means a truncated chunk:
            // keep what we have instead of failing the whole file.
            Err(XdfError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                index.damaged_at = Some(chunk_start);
                break;
            }
            Err(e) => return Err(e),
        }
    }

    for s in &mut index.streams {
        deduce_missing_first_timestamps(s);
    }
    Ok(index)
}

fn index_one_chunk<R: Read + Seek>(
    p: &mut Pos<R>,
    file_len: u64,
    index: &mut Index,
) -> Result<Step> {
    let Some(len) = p.varlen()? else {
        return Ok(Step::Damaged);
    };
    if len < 2 {
        return Ok(Step::Damaged);
    }
    let tag = p.u16()?;
    let content_start = p.pos;
    let chunk_end = content_start + (len - 2);
    if chunk_end > file_len {
        return Ok(Step::Damaged); // truncated: the recording was cut off
    }
    let content_len = chunk_end - content_start;

    match tag {
        tag::FILE_HEADER => index.header_xml = p.string(content_len)?,
        tag::STREAM_HEADER if content_len >= 4 => {
            let id = p.u32()?;
            let xml = p.string(content_len - 4)?;
            let info = StreamInfo::from_xml(xml, content_start)?;
            // A repeated header (allowed by the spec) replaces the old one.
            if let Some(s) = index.streams.iter_mut().find(|s| s.id == id) {
                s.info = info;
            } else {
                index.streams.push(Stream {
                    id,
                    info,
                    footer: None,
                    clock_offsets: Vec::new(),
                    chunks: Vec::new(),
                    sample_count: 0,
                });
            }
        }
        tag::SAMPLES if content_len >= 6 => {
            let id = p.u32()?;
            let Some(n_samples) = p.varlen()? else {
                return Ok(Step::Damaged);
            };
            let data_offset = p.pos;
            if data_offset > chunk_end || n_samples > u64::from(u32::MAX) {
                return Ok(Step::Damaged);
            }
            // Peek at the first sample's timestamp: 1 or 9 bytes, and the only
            // sample data the index pass reads. It makes seeking possible.
            let first_timestamp = if n_samples > 0 && data_offset < chunk_end {
                match p.u8()? {
                    8 if data_offset + 9 <= chunk_end => Some(p.f64()?),
                    _ => None,
                }
            } else {
                None
            };
            match index.streams.iter_mut().find(|s| s.id == id) {
                Some(s) => {
                    s.sample_count += n_samples;
                    s.chunks.push(ChunkEntry {
                        data_offset,
                        data_len: chunk_end - data_offset,
                        n_samples: n_samples as u32,
                        first_timestamp,
                    });
                }
                None => index.orphan_chunks += 1,
            }
        }
        tag::CLOCK_OFFSET if content_len >= 20 => {
            let id = p.u32()?;
            let collection_time = p.f64()?;
            let offset = p.f64()?;
            match index.streams.iter_mut().find(|s| s.id == id) {
                Some(s) => s.clock_offsets.push(ClockOffset {
                    collection_time,
                    offset,
                }),
                None => index.orphan_chunks += 1,
            }
        }
        tag::STREAM_FOOTER if content_len >= 4 => {
            let id = p.u32()?;
            let xml = p.string(content_len - 4)?;
            let num = |t: &str| xml::top_level_text(&xml, t);
            let footer = StreamFooter {
                first_timestamp: num("first_timestamp").and_then(|v| v.parse().ok()),
                last_timestamp: num("last_timestamp").and_then(|v| v.parse().ok()),
                sample_count: num("sample_count").and_then(|v| v.parse().ok()),
                xml,
            };
            match index.streams.iter_mut().find(|s| s.id == id) {
                Some(s) => s.footer = Some(footer),
                None => index.orphan_chunks += 1,
            }
        }
        // Boundary chunks, unknown tags and too-short known chunks: skip.
        _ => {}
    }
    p.skip_to(chunk_end)?;
    Ok(Step::Continue)
}

/// Fills `first_timestamp` of chunks that didn't store one: previous chunk's
/// first timestamp + its sample count / nominal rate. (pyxdf instead counts
/// from the last *sample* of the previous chunk; the two agree whenever the
/// previous chunk is regularly sampled, which is the only case where samples
/// are written without timestamps in practice.)
fn deduce_missing_first_timestamps(s: &mut Stream) {
    if !s.info.is_regular() {
        return;
    }
    let dt = 1.0 / s.info.nominal_srate;
    let mut expected: Option<f64> = None;
    for c in &mut s.chunks {
        if c.first_timestamp.is_none() {
            c.first_timestamp = expected;
        }
        expected = c.first_timestamp.map(|t| t + f64::from(c.n_samples) * dt);
    }
}

// ---------------------------------------------------------------------------
// Decoding sample chunks
// ---------------------------------------------------------------------------

/// Decoded values of one chunk, in the stream's own type, interleaved
/// (`s0c0 s0c1 … s1c0 …`), exactly as LSL delivers them.
///
/// The original type is kept so that republishing (XDF → LSL) is lossless.
/// The viewer converts to `f32` once, at ingest.
#[derive(Debug)]
pub enum SampleData {
    /// `float32` streams.
    Float32(Vec<f32>),
    /// `double64` streams.
    Double64(Vec<f64>),
    /// `int8` streams.
    Int8(Vec<i8>),
    /// `int16` streams.
    Int16(Vec<i16>),
    /// `int32` streams.
    Int32(Vec<i32>),
    /// `int64` streams.
    Int64(Vec<i64>),
    /// String (marker) streams: all strings concatenated in `text`, value `i`
    /// is `text[ends[i-1]..ends[i]]`. Two buffers instead of one `String` per
    /// value, so decoding allocates nothing once the buffers have grown.
    Strings {
        /// All values back to back.
        text: String,
        /// End offset of each value in `text`.
        ends: Vec<usize>,
    },
}

impl Default for SampleData {
    fn default() -> Self {
        SampleData::Float32(Vec::new())
    }
}

impl SampleData {
    /// Clears the buffer for a chunk of `format`, keeping its capacity. Only
    /// switching to a different format allocates.
    fn prepare(&mut self, format: ChannelFormat, n_values: usize) {
        let matches = matches!(
            (&*self, format),
            (SampleData::Float32(_), ChannelFormat::Float32)
                | (SampleData::Double64(_), ChannelFormat::Double64)
                | (SampleData::Int8(_), ChannelFormat::Int8)
                | (SampleData::Int16(_), ChannelFormat::Int16)
                | (SampleData::Int32(_), ChannelFormat::Int32)
                | (SampleData::Int64(_), ChannelFormat::Int64)
                | (SampleData::Strings { .. }, ChannelFormat::String)
        );
        if !matches {
            *self = match format {
                ChannelFormat::Float32 => SampleData::Float32(Vec::new()),
                ChannelFormat::Double64 => SampleData::Double64(Vec::new()),
                ChannelFormat::Int8 => SampleData::Int8(Vec::new()),
                ChannelFormat::Int16 => SampleData::Int16(Vec::new()),
                ChannelFormat::Int32 => SampleData::Int32(Vec::new()),
                ChannelFormat::Int64 => SampleData::Int64(Vec::new()),
                ChannelFormat::String => SampleData::Strings {
                    text: String::new(),
                    ends: Vec::new(),
                },
            };
        }
        match self {
            SampleData::Float32(v) => prepare_vec(v, n_values),
            SampleData::Double64(v) => prepare_vec(v, n_values),
            SampleData::Int8(v) => prepare_vec(v, n_values),
            SampleData::Int16(v) => prepare_vec(v, n_values),
            SampleData::Int32(v) => prepare_vec(v, n_values),
            SampleData::Int64(v) => prepare_vec(v, n_values),
            SampleData::Strings { text, ends } => {
                text.clear();
                prepare_vec(ends, n_values);
            }
        }
    }
}

fn prepare_vec<T>(v: &mut Vec<T>, n: usize) {
    v.clear();
    v.reserve(n); // no-op once the capacity is large enough
}

/// One decoded Samples chunk. Reuse one block per stream: decoding into it
/// then allocates nothing after the first few chunks.
#[derive(Debug, Default)]
pub struct SampleBlock {
    /// One timestamp per sample (missing ones are filled in, see
    /// [`SampleReader::read_chunk`]).
    pub timestamps: Vec<f64>,
    /// Interleaved values, `timestamps.len() × channel_count` of them.
    pub data: SampleData,
    /// Channels per sample.
    pub channel_count: usize,
}

impl SampleBlock {
    /// An empty block; buffers grow on first use.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of samples.
    pub fn len(&self) -> usize {
        self.timestamps.len()
    }

    /// `true` if the block holds no samples.
    pub fn is_empty(&self) -> bool {
        self.timestamps.is_empty()
    }

    /// Converts numeric values to interleaved `f32` into `out` (replacing its
    /// contents, reusing its capacity). Returns `false` for string streams.
    ///
    /// Note: `i64`/`f64` → `f32` loses precision; that is fine for display.
    pub fn to_f32(&self, out: &mut Vec<f32>) -> bool {
        out.clear();
        match &self.data {
            SampleData::Float32(v) => out.extend_from_slice(v),
            SampleData::Double64(v) => out.extend(v.iter().map(|&x| x as f32)),
            SampleData::Int8(v) => out.extend(v.iter().map(|&x| f32::from(x))),
            SampleData::Int16(v) => out.extend(v.iter().map(|&x| f32::from(x))),
            SampleData::Int32(v) => out.extend(v.iter().map(|&x| x as f32)),
            SampleData::Int64(v) => out.extend(v.iter().map(|&x| x as f32)),
            SampleData::Strings { .. } => return false,
        }
        true
    }

    /// The string value of `sample`, `channel` (string streams only).
    pub fn string(&self, sample: usize, channel: usize) -> Option<&str> {
        let SampleData::Strings { text, ends } = &self.data else {
            return None;
        };
        let i = sample * self.channel_count + channel;
        let end = *ends.get(i)?;
        let start = if i == 0 { 0 } else { ends[i - 1] };
        text.get(start..end)
    }
}

/// Decodes Samples chunks found by the index. Owns its own file handle and
/// one reusable byte buffer.
pub struct SampleReader<R> {
    r: R,
    buf: Vec<u8>,
}

impl<R: Read + Seek> SampleReader<R> {
    /// Wraps any seekable reader (a `File`, or a `Cursor` in tests).
    pub fn new(r: R) -> Self {
        SampleReader { r, buf: Vec::new() }
    }

    /// Reads and decodes one chunk of `info`'s stream into `out`.
    ///
    /// Samples stored without a timestamp get `previous + 1/nominal_srate`
    /// (`previous` for irregular streams), as in pyxdf. Leading samples without
    /// a timestamp use the chunk's (possibly deduced) `first_timestamp`.
    pub fn read_chunk(
        &mut self,
        info: &StreamInfo,
        entry: &ChunkEntry,
        out: &mut SampleBlock,
    ) -> Result<()> {
        let len = usize::try_from(entry.data_len).map_err(|_| XdfError::Malformed {
            offset: entry.data_offset,
            what: "chunk larger than the address space",
        })?;
        if self.buf.len() < len {
            self.buf.resize(len, 0); // grows only; later chunks reuse it
        }
        self.r.seek(SeekFrom::Start(entry.data_offset))?;
        self.r.read_exact(&mut self.buf[..len])?;
        decode_samples(&self.buf[..len], info, entry.n_samples as usize, out).map_err(|what| {
            XdfError::Malformed {
                offset: entry.data_offset,
                what,
            }
        })?;
        fill_missing_timestamps(
            &mut out.timestamps,
            info.nominal_srate,
            entry.first_timestamp,
        );
        Ok(())
    }
}

/// Decodes `n` samples from `bytes` (which starts at the first sample).
/// Errors are a static description; the caller adds the file offset.
pub(crate) fn decode_samples(
    bytes: &[u8],
    info: &StreamInfo,
    n: usize,
    out: &mut SampleBlock,
) -> std::result::Result<(), &'static str> {
    let cc = info.channel_count;
    out.channel_count = cc;
    out.timestamps.clear();
    out.timestamps.reserve(n);
    out.data.prepare(info.format, n * cc);
    let ts = &mut out.timestamps;
    // One `match` per chunk, not per sample: each arm runs a whole loop that
    // the compiler specialises for that value type.
    match &mut out.data {
        SampleData::Float32(v) => decode_numeric(bytes, n, cc, ts, v, f32::from_le_bytes),
        SampleData::Double64(v) => decode_numeric(bytes, n, cc, ts, v, f64::from_le_bytes),
        SampleData::Int8(v) => decode_numeric(bytes, n, cc, ts, v, i8::from_le_bytes),
        SampleData::Int16(v) => decode_numeric(bytes, n, cc, ts, v, i16::from_le_bytes),
        SampleData::Int32(v) => decode_numeric(bytes, n, cc, ts, v, i32::from_le_bytes),
        SampleData::Int64(v) => decode_numeric(bytes, n, cc, ts, v, i64::from_le_bytes),
        SampleData::Strings { text, ends } => decode_strings(bytes, n, cc, ts, text, ends),
    }
}

/// Splits off the per-sample timestamp (`NaN` if the sample has none).
fn take_timestamp<'a>(
    rest: &'a [u8],
    ts: &mut Vec<f64>,
) -> std::result::Result<&'a [u8], &'static str> {
    // Lifetimes: `'a` says the returned slice points into the same buffer as
    // `rest`. The compiler uses it to check we never keep a slice of a buffer
    // that has been freed or reused.
    match rest.split_first() {
        Some((0, r)) => {
            ts.push(f64::NAN);
            Ok(r)
        }
        Some((8, r)) => {
            let (b, r) = r.split_first_chunk::<8>().ok_or("truncated timestamp")?;
            ts.push(f64::from_le_bytes(*b));
            Ok(r)
        }
        Some(_) => Err("invalid timestamp byte count"),
        None => Err("chunk ends before its last sample"),
    }
}

/// Decodes fixed-size values. `N` is the size of one value in bytes; a
/// *const generic* lets one function handle all six numeric types, with
/// `conv` (e.g. `f32::from_le_bytes`) turning `N` bytes into a value. The
/// compiler emits one specialised copy per type, so this costs nothing at
/// runtime.
fn decode_numeric<T, const N: usize>(
    mut rest: &[u8],
    n: usize,
    cc: usize,
    ts: &mut Vec<f64>,
    vals: &mut Vec<T>,
    conv: fn([u8; N]) -> T,
) -> std::result::Result<(), &'static str> {
    let row = cc * N;
    for _ in 0..n {
        rest = take_timestamp(rest, ts)?;
        let (row_bytes, r) = rest
            .split_at_checked(row)
            .ok_or("chunk ends inside a sample")?;
        // `as_chunks::<N>()` views the bytes as `[u8; N]` arrays (the
        // remainder is empty because `row` is a multiple of `N`).
        vals.extend(row_bytes.as_chunks::<N>().0.iter().map(|&b| conv(b)));
        rest = r;
    }
    Ok(())
}

fn decode_strings(
    mut rest: &[u8],
    n: usize,
    cc: usize,
    ts: &mut Vec<f64>,
    text: &mut String,
    ends: &mut Vec<usize>,
) -> std::result::Result<(), &'static str> {
    for _ in 0..n {
        rest = take_timestamp(rest, ts)?;
        for _ in 0..cc {
            let (&width, r) = rest.split_first().ok_or("truncated string length")?;
            let (len, r) = match width {
                1 => (r.first().map(|&b| u64::from(b)), r.get(1..)),
                4 => (
                    r.first_chunk::<4>()
                        .map(|b| u64::from(u32::from_le_bytes(*b))),
                    r.get(4..),
                ),
                8 => (
                    r.first_chunk::<8>().map(|b| u64::from_le_bytes(*b)),
                    r.get(8..),
                ),
                _ => return Err("invalid string length width"),
            };
            let (len, r) = len.zip(r).ok_or("truncated string length")?;
            let len = usize::try_from(len).map_err(|_| "string too long")?;
            let (s, r) = r.split_at_checked(len).ok_or("truncated string")?;
            match std::str::from_utf8(s) {
                Ok(s) => text.push_str(s),
                Err(_) => text.push_str(&String::from_utf8_lossy(s)),
            }
            ends.push(text.len());
            rest = r;
        }
    }
    Ok(())
}

/// Replaces `NaN` (missing) timestamps: `previous + 1/srate`, or `previous`
/// for irregular streams. A missing first timestamp comes from `hint` (the
/// index's first timestamp) or is counted back from the first stored one.
fn fill_missing_timestamps(ts: &mut [f64], srate: f64, hint: Option<f64>) {
    if !ts.iter().any(|t| t.is_nan()) {
        return; // the common case: LabRecorder stores every timestamp
    }
    let dt = if srate > 0.0 { 1.0 / srate } else { 0.0 };
    if ts[0].is_nan() {
        if let Some(h) = hint {
            ts[0] = h;
        } else if let Some(k) = ts.iter().position(|t| !t.is_nan()) {
            ts[0] = ts[k] - k as f64 * dt;
        } else {
            return; // nothing to anchor on
        }
    }
    for i in 1..ts.len() {
        if ts[i].is_nan() {
            ts[i] = ts[i - 1] + dt;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests, on a small XDF file generated in memory
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// Minimal XDF writer for tests.
    pub(crate) struct Writer(pub Vec<u8>);

    impl Writer {
        pub fn new() -> Self {
            Writer(MAGIC.to_vec())
        }
        fn chunk(&mut self, tag: u16, content: &[u8]) {
            let len = content.len() as u64 + 2;
            if len <= 255 {
                self.0.push(1);
                self.0.push(len as u8);
            } else {
                self.0.push(8);
                self.0.extend_from_slice(&len.to_le_bytes());
            }
            self.0.extend_from_slice(&tag.to_le_bytes());
            self.0.extend_from_slice(content);
        }
        pub fn file_header(&mut self) {
            self.chunk(
                tag::FILE_HEADER,
                b"<?xml version=\"1.0\"?><info><version>1.0</version></info>",
            );
        }
        pub fn stream_header(&mut self, id: u32, name: &str, cc: usize, srate: f64, fmt: &str) {
            let xml = format!(
                "<?xml version=\"1.0\"?><info><name>{name}</name><type>T</type>\
                 <channel_count>{cc}</channel_count><nominal_srate>{srate}</nominal_srate>\
                 <channel_format>{fmt}</channel_format><desc><channels>\
                 <channel><label>A</label></channel><channel><label>B</label></channel>\
                 </channels></desc></info>"
            );
            let mut c = id.to_le_bytes().to_vec();
            c.extend_from_slice(xml.as_bytes());
            self.chunk(tag::STREAM_HEADER, &c);
        }
        /// `samples`: (timestamp or None, raw little-endian value bytes).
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
        pub fn clock_offset(&mut self, id: u32, t: f64, o: f64) {
            let mut c = id.to_le_bytes().to_vec();
            c.extend_from_slice(&t.to_le_bytes());
            c.extend_from_slice(&o.to_le_bytes());
            self.chunk(tag::CLOCK_OFFSET, &c);
        }
        pub fn boundary(&mut self) {
            self.chunk(tag::BOUNDARY, &[0x43; 16]);
        }
        pub fn footer(&mut self, id: u32, count: u64) {
            let xml = format!(
                "<?xml version=\"1.0\"?><info><first_timestamp>10</first_timestamp>\
                 <last_timestamp>10.05</last_timestamp><sample_count>{count}</sample_count></info>"
            );
            let mut c = id.to_le_bytes().to_vec();
            c.extend_from_slice(xml.as_bytes());
            self.chunk(tag::STREAM_FOOTER, &c);
        }
    }

    pub(crate) fn f32_row(vals: &[f32]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn string_row(vals: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for s in vals {
            out.push(1);
            out.push(s.len() as u8);
            out.extend_from_slice(s.as_bytes());
        }
        out
    }

    /// Two streams: id 1 = 2 ch float32 @ 100 Hz, id 7 = 1 ch string markers.
    fn example() -> Vec<u8> {
        let mut w = Writer::new();
        w.file_header();
        w.stream_header(1, "Sig", 2, 100.0, "float32");
        w.stream_header(7, "Mk", 1, 0.0, "string");
        w.samples(
            1,
            &[
                (Some(10.0), f32_row(&[1.0, -1.0])),
                (None, f32_row(&[2.0, -2.0])),
                (Some(10.02), f32_row(&[3.0, -3.0])),
            ],
        );
        w.clock_offset(1, 100.0, 0.5);
        w.samples(7, &[(Some(10.01), string_row(&["stim"]))]);
        w.boundary();
        // Second chunk with no timestamps at all: deduced from the first one.
        w.samples(
            1,
            &[(None, f32_row(&[4.0, -4.0])), (None, f32_row(&[5.0, -5.0]))],
        );
        w.clock_offset(1, 200.0, 0.7);
        w.footer(1, 5);
        w.0
    }

    fn index_of(bytes: Vec<u8>) -> Index {
        let len = bytes.len() as u64;
        build_index(Cursor::new(bytes), len).expect("example is valid")
    }

    #[test]
    fn index_finds_streams_chunks_offsets_and_footer() {
        let idx = index_of(example());
        assert!(idx.header_xml.contains("<version>1.0</version>"));
        assert_eq!(idx.damaged_at, None);
        assert_eq!(idx.streams.len(), 2);

        let sig = &idx.streams[0];
        assert_eq!((sig.id, sig.info.name.as_str()), (1, "Sig"));
        assert_eq!(sig.info.channel_count, 2);
        assert_eq!(sig.info.nominal_srate, 100.0);
        assert_eq!(sig.info.format, ChannelFormat::Float32);
        assert_eq!(sig.info.channel_labels, vec!["A", "B"]);
        assert_eq!(sig.sample_count, 5);
        assert_eq!(sig.chunks.len(), 2);
        assert_eq!(sig.chunks[0].first_timestamp, Some(10.0));
        // Deduced: 10.0 + 3 samples / 100 Hz.
        let deduced = sig.chunks[1].first_timestamp.expect("deduced");
        assert!((deduced - 10.03).abs() < 1e-12);
        assert_eq!(sig.clock_offsets.len(), 2);
        assert_eq!(sig.footer.as_ref().and_then(|f| f.sample_count), Some(5));

        let mk = &idx.streams[1];
        assert_eq!(mk.info.format, ChannelFormat::String);
        assert!(!mk.info.is_regular());
    }

    #[test]
    fn decodes_values_and_fills_missing_timestamps() {
        let bytes = example();
        let idx = index_of(bytes.clone());
        let mut reader = SampleReader::new(Cursor::new(bytes));
        let mut block = SampleBlock::new();

        let sig = &idx.streams[0];
        reader
            .read_chunk(&sig.info, &sig.chunks[0], &mut block)
            .expect("decodes");
        assert_eq!(block.len(), 3);
        assert_eq!(block.timestamps[0], 10.0);
        assert!((block.timestamps[1] - 10.01).abs() < 1e-12); // filled in
        assert_eq!(block.timestamps[2], 10.02);
        let mut f = Vec::new();
        assert!(block.to_f32(&mut f));
        assert_eq!(f, vec![1.0, -1.0, 2.0, -2.0, 3.0, -3.0]);

        reader
            .read_chunk(&sig.info, &sig.chunks[1], &mut block)
            .expect("decodes");
        assert!((block.timestamps[0] - 10.03).abs() < 1e-12);
        assert!((block.timestamps[1] - 10.04).abs() < 1e-12);

        let mk = &idx.streams[1];
        let mut mblock = SampleBlock::new();
        reader
            .read_chunk(&mk.info, &mk.chunks[0], &mut mblock)
            .expect("decodes");
        assert_eq!(mblock.string(0, 0), Some("stim"));
        assert_eq!(mblock.timestamps, vec![10.01]);
        assert!(!mblock.to_f32(&mut f));
    }

    #[test]
    fn truncated_file_keeps_everything_before_the_cut() {
        let mut bytes = example();
        let full = bytes.len();
        bytes.truncate(full - 10); // cut into the footer
        let idx = index_of(bytes);
        assert!(idx.damaged_at.is_some());
        assert_eq!(idx.streams[0].chunks.len(), 2);
        assert!(idx.streams[0].footer.is_none());
    }

    #[test]
    fn rejects_non_xdf() {
        let r = build_index(Cursor::new(b"PK\x03\x04rest".to_vec()), 8);
        assert!(matches!(r, Err(XdfError::NotXdf)));
        let r = build_index(Cursor::new(b"XD".to_vec()), 2);
        assert!(matches!(r, Err(XdfError::NotXdf)));
    }

    #[test]
    fn clock_fit_is_a_line_through_two_points() {
        let idx = index_of(example());
        let fit = idx.streams[0].clock_fit().expect("two offsets");
        assert!((fit.slope - 0.002).abs() < 1e-12); // 0.2 s over 100 s
        assert!((fit.apply(100.0) - 100.5).abs() < 1e-9);
        assert!((fit.apply(200.0) - 200.7).abs() < 1e-9);
        assert!(idx.streams[1].clock_fit().is_none());
    }

    #[test]
    fn seek_finds_the_chunk_containing_a_time() {
        let idx = index_of(example());
        let sig = &idx.streams[0];
        assert_eq!(sig.chunk_index_at(0.0), 0);
        assert_eq!(sig.chunk_index_at(10.025), 0);
        assert_eq!(sig.chunk_index_at(10.035), 1);
        assert_eq!(sig.chunk_index_at(99.0), 1);
    }

    #[test]
    fn missing_timestamps_without_any_anchor_stay_nan() {
        let mut ts = [f64::NAN, f64::NAN];
        fill_missing_timestamps(&mut ts, 100.0, None);
        assert!(ts.iter().all(|t| t.is_nan()));
        let mut ts = [f64::NAN, f64::NAN, 5.0];
        fill_missing_timestamps(&mut ts, 10.0, None);
        for (got, want) in ts.iter().zip([4.8, 4.9, 5.0]) {
            assert!((got - want).abs() < 1e-12, "{got} vs {want}");
        }
    }
}

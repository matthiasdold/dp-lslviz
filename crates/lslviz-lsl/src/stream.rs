//! Safe wrappers around liblsl's stream objects.
//!
//! Each wrapper owns one C object and frees it in `Drop` (Python analogy: a
//! context manager whose `__exit__` can't be forgotten). Each also holds an
//! [`Lsl`], which keeps the library loaded while the object exists.

use std::ffi::{CStr, CString, c_char, c_ulong};
use std::ptr;

use crate::ffi::{InfoPtr, InletPtr, OutletPtr};
use crate::{Lsl, LslError};

/// Value type of a stream's channels (`lsl_channel_format_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelFormat {
    /// 32-bit float.
    Float32,
    /// 64-bit float.
    Double64,
    /// Variable-length string (marker streams).
    String,
    /// 32-bit integer.
    Int32,
    /// 16-bit integer.
    Int16,
    /// 8-bit integer.
    Int8,
    /// 64-bit integer.
    Int64,
    /// Unknown or undefined.
    Undefined,
}

impl ChannelFormat {
    fn to_c(self) -> i32 {
        match self {
            ChannelFormat::Float32 => 1,
            ChannelFormat::Double64 => 2,
            ChannelFormat::String => 3,
            ChannelFormat::Int32 => 4,
            ChannelFormat::Int16 => 5,
            ChannelFormat::Int8 => 6,
            ChannelFormat::Int64 => 7,
            ChannelFormat::Undefined => 0,
        }
    }

    fn from_c(v: i32) -> Self {
        match v {
            1 => ChannelFormat::Float32,
            2 => ChannelFormat::Double64,
            3 => ChannelFormat::String,
            4 => ChannelFormat::Int32,
            5 => ChannelFormat::Int16,
            6 => ChannelFormat::Int8,
            7 => ChannelFormat::Int64,
            _ => ChannelFormat::Undefined,
        }
    }

    /// `true` for every format except strings and undefined.
    pub fn is_numeric(self) -> bool {
        !matches!(self, ChannelFormat::String | ChannelFormat::Undefined)
    }
}

/// Flags for [`Inlet::set_postprocessing`] (`lsl_processing_options_t`).
pub mod postprocessing {
    /// Map remote timestamps onto this machine's `local_clock`.
    pub const CLOCKSYNC: u32 = 1;
    /// Smooth timestamps of regular streams (hides gaps, so don't use it
    /// where drops must be detected).
    pub const DEJITTER: u32 = 2;
    /// Force timestamps to increase.
    pub const MONOTONIZE: u32 = 4;
    /// Make the inlet safe to use from several threads (not needed: we use
    /// one thread per inlet).
    pub const THREADSAFE: u32 = 8;
}

/// Fields liblsl's XML parser requires (numbers parsed with `stod`/`stoi`,
/// and a non-empty uid), with placeholder values, plus the session id:
/// without it the outlet answers no query (resolvers ask for session
/// `default`).
const REQUIRED_FIELDS: [(&str, &str); 8] = [
    ("session_id", "default"),
    ("version", "1.1"),
    ("created_at", "0"),
    ("uid", "replaced-by-the-outlet"),
    ("v4data_port", "0"),
    ("v4service_port", "0"),
    ("v6data_port", "0"),
    ("v6service_port", "0"),
];

/// Adds the [`REQUIRED_FIELDS`] that are missing or empty among the
/// top-level fields of `<info>` (those before `<desc>`).
fn complete_info_xml(xml: &str) -> String {
    let Some(end) = xml.find("<desc").or_else(|| xml.rfind("</info>")) else {
        return xml.to_string(); // not a stream description; liblsl will say why
    };
    let (mut head, tail) = (xml[..end].to_string(), &xml[end..]);
    for (tag, value) in REQUIRED_FIELDS {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        let filled = match (head.find(&open), head.find(&close)) {
            (Some(a), Some(b)) if b > a => !head[a + open.len()..b].trim().is_empty(),
            _ => false,
        };
        if filled {
            continue;
        }
        // Drop an empty or self-closing element, then add the value.
        for empty in [
            format!("{open}{close}"),
            format!("<{tag}/>"),
            format!("<{tag} />"),
        ] {
            head = head.replace(&empty, "");
        }
        head.push_str(&format!("{open}{value}{close}"));
    }
    head + tail
}

fn cstring(s: &str) -> Result<CString, LslError> {
    CString::new(s).map_err(|_| LslError::Nul(s.to_string()))
}

/// Copies a C string returned by liblsl (owned by liblsl) into a `String`.
fn owned_str(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: liblsl returns NUL-terminated strings that stay valid while the
    // stream info exists; we copy before returning.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------

/// One channel's description from the stream metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelDesc {
    /// Channel name, e.g. `Fp1` or `Ch005`.
    pub label: String,
    /// Content type, e.g. `EEG`, `EMG`, `ECOG`.
    pub kind: String,
    /// Physical unit, e.g. `microvolts`.
    pub unit: String,
}

/// Metadata of a stream: name, type, channel count, rate, format, …
pub struct StreamInfo {
    lsl: Lsl,
    ptr: InfoPtr,
}

// SAFETY: a streaminfo is a heap object owned exclusively by this wrapper;
// moving it to another thread is fine. (Not `Sync`: no shared use.)
unsafe impl Send for StreamInfo {}

impl StreamInfo {
    /// Describes a new stream. `nominal_srate` 0 = irregular (markers).
    pub fn new(
        lsl: &Lsl,
        name: &str,
        stream_type: &str,
        channel_count: usize,
        nominal_srate: f64,
        format: ChannelFormat,
        source_id: &str,
    ) -> Result<StreamInfo, LslError> {
        let (n, t, s) = (cstring(name)?, cstring(stream_type)?, cstring(source_id)?);
        let channels = i32::try_from(channel_count).map_err(|_| LslError::Argument)?;
        // SAFETY: the three pointers are valid NUL-terminated strings for the
        // duration of the call (liblsl copies them); numbers are plain values.
        let ptr = unsafe {
            (lsl.fns().create_streaminfo)(
                n.as_ptr(),
                t.as_ptr(),
                channels,
                nominal_srate,
                format.to_c(),
                s.as_ptr(),
            )
        };
        if ptr.is_null() {
            return Err(LslError::Create("stream info"));
        }
        Ok(StreamInfo {
            lsl: lsl.clone(),
            ptr,
        })
    }

    /// A stream description from its complete XML, as recorded in an XDF
    /// stream header: name, type, format, rate and the whole `<desc>`
    /// (channel labels, units, amplifier settings, …) are kept. An outlet
    /// made from it gets its own uid, hostname and creation time.
    ///
    /// liblsl insists on a few fields an outlet replaces anyway (`uid`,
    /// `version`, `created_at`, the four ports) and on a session id;
    /// missing or empty ones are filled in first, so headers from any
    /// recorder work.
    pub fn from_xml(lsl: &Lsl, xml: &str) -> Result<StreamInfo, LslError> {
        let x = cstring(&complete_info_xml(xml))?;
        // SAFETY: `x` is a valid NUL-terminated string for the whole call;
        // liblsl parses it into a new object that we own from here on.
        let ptr = unsafe { (lsl.fns().streaminfo_from_xml)(x.as_ptr()) };
        if ptr.is_null() {
            return Err(LslError::Create("stream info from XML"));
        }
        let info = StreamInfo {
            lsl: lsl.clone(),
            ptr,
        };
        // liblsl reports a parse error as the name "(invalid: reason)".
        let name = info.name();
        if let Some(reason) = name.strip_prefix("(invalid: ") {
            return Err(LslError::InvalidXml(
                reason.trim_end_matches(')').to_string(),
            ));
        }
        Ok(info)
    }

    /// Adds `<channels><channel><label>…` entries to the metadata.
    pub fn set_channel_labels<S: AsRef<str>>(&mut self, labels: &[S]) -> Result<(), LslError> {
        let f = self.lsl.fns();
        let (channels, channel, label) =
            (cstring("channels")?, cstring("channel")?, cstring("label")?);
        // SAFETY: `self.ptr` is a live streaminfo; the XML handles returned
        // by liblsl point into it and are only used within this function.
        unsafe {
            let desc = (f.get_desc)(self.ptr);
            let chs = (f.append_child)(desc, channels.as_ptr());
            for l in labels {
                let value = cstring(l.as_ref())?;
                let ch = (f.append_child)(chs, channel.as_ptr());
                (f.append_child_value)(ch, label.as_ptr(), value.as_ptr());
            }
        }
        Ok(())
    }

    /// The channel descriptions from the metadata
    /// (`<desc><channels><channel><label/><type/><unit/>…`), in order.
    ///
    /// Empty if the stream has none, and always empty for infos from
    /// [`resolve_all`]: discovery only sends the short header. The full
    /// metadata comes from a connected inlet, see [`Inlet::full_info`].
    /// Missing fields are empty strings.
    pub fn channels(&self) -> Vec<ChannelDesc> {
        let f = self.lsl.fns();
        // `c"…"` is a C string literal (`&CStr`, NUL-terminated at compile
        // time): no allocation and no error case, unlike `CString::new`.
        let (channels, channel) = (c"channels", c"channel");
        let (label, kind, unit) = (c"label", c"type", c"unit");
        let limit = self.channel_count();
        let mut out = Vec::new();
        // SAFETY: `self.ptr` is a live streaminfo. The XML handles point
        // into it and are only used inside this block, while `self` lives.
        // liblsl returns an "empty" handle (never null) for missing
        // elements, which `empty` detects; `child_value_n` returns a
        // NUL-terminated string (possibly "") owned by the XML tree, which
        // `owned_str` copies at once.
        unsafe {
            let desc = (f.get_desc)(self.ptr);
            let chs = (f.child)(desc, channels.as_ptr());
            if (f.empty)(chs) != 0 {
                return out;
            }
            let mut ch = (f.child)(chs, channel.as_ptr());
            // `limit` guards against malformed metadata with extra entries.
            while (f.empty)(ch) == 0 && out.len() < limit {
                out.push(ChannelDesc {
                    label: owned_str((f.child_value_n)(ch, label.as_ptr())),
                    kind: owned_str((f.child_value_n)(ch, kind.as_ptr())),
                    unit: owned_str((f.child_value_n)(ch, unit.as_ptr())),
                });
                ch = (f.next_sibling_n)(ch, channel.as_ptr());
            }
        }
        out
    }

    /// Stream name.
    pub fn name(&self) -> String {
        // SAFETY: `self.ptr` is a live streaminfo.
        owned_str(unsafe { (self.lsl.fns().get_name)(self.ptr) })
    }

    /// Content type (e.g. `EEG`, `Markers`).
    pub fn stream_type(&self) -> String {
        // SAFETY: `self.ptr` is a live streaminfo.
        owned_str(unsafe { (self.lsl.fns().get_type)(self.ptr) })
    }

    /// Number of channels.
    pub fn channel_count(&self) -> usize {
        // SAFETY: `self.ptr` is a live streaminfo.
        let n = unsafe { (self.lsl.fns().get_channel_count)(self.ptr) };
        usize::try_from(n).unwrap_or(0)
    }

    /// Nominal rate in Hz; 0 = irregular.
    pub fn nominal_srate(&self) -> f64 {
        // SAFETY: `self.ptr` is a live streaminfo.
        unsafe { (self.lsl.fns().get_nominal_srate)(self.ptr) }
    }

    /// Value type of the channels.
    pub fn channel_format(&self) -> ChannelFormat {
        // SAFETY: `self.ptr` is a live streaminfo.
        ChannelFormat::from_c(unsafe { (self.lsl.fns().get_channel_format)(self.ptr) })
    }

    /// Source id (may be empty).
    pub fn source_id(&self) -> String {
        // SAFETY: `self.ptr` is a live streaminfo.
        owned_str(unsafe { (self.lsl.fns().get_source_id)(self.ptr) })
    }

    /// Host the stream comes from.
    pub fn hostname(&self) -> String {
        // SAFETY: `self.ptr` is a live streaminfo.
        owned_str(unsafe { (self.lsl.fns().get_hostname)(self.ptr) })
    }

    /// Unique id of this stream instance.
    pub fn uid(&self) -> String {
        // SAFETY: `self.ptr` is a live streaminfo.
        owned_str(unsafe { (self.lsl.fns().get_uid)(self.ptr) })
    }
}

impl Drop for StreamInfo {
    fn drop(&mut self) {
        // SAFETY: we own `self.ptr` and it is destroyed exactly once, here.
        unsafe { (self.lsl.fns().destroy_streaminfo)(self.ptr) }
    }
}

/// Finds all streams on the network, waiting up to `wait_s` seconds.
pub fn resolve_all(lsl: &Lsl, wait_s: f64) -> Result<Vec<StreamInfo>, LslError> {
    const MAX: usize = 1024;
    let mut buf: Vec<InfoPtr> = vec![ptr::null_mut(); MAX];
    // SAFETY: `buf` has room for MAX pointers, and we pass MAX as its size.
    let n = unsafe { (lsl.fns().resolve_all)(buf.as_mut_ptr(), MAX as u32, wait_s) };
    if n < 0 {
        LslError::check(n)?;
    }
    // Each returned info is now ours to destroy: wrapping it in `StreamInfo`
    // makes `Drop` do that.
    Ok(buf[..n as usize]
        .iter()
        .filter(|p| !p.is_null())
        .map(|&ptr| StreamInfo {
            lsl: lsl.clone(),
            ptr,
        })
        .collect())
}

// ---------------------------------------------------------------------------

/// Interleaved values of a chunk in a stream's own type, for
/// [`Outlet::push_chunk_stamped`]. An enum of slices: one function serves
/// every numeric type, and the caller doesn't have to convert (republishing
/// stays lossless).
#[derive(Clone, Copy, Debug)]
pub enum Values<'a> {
    F32(&'a [f32]),
    F64(&'a [f64]),
    I8(&'a [i8]),
    I16(&'a [i16]),
    I32(&'a [i32]),
    I64(&'a [i64]),
}

impl Values<'_> {
    /// Number of values (samples × channels).
    pub fn len(&self) -> usize {
        match self {
            Values::F32(v) => v.len(),
            Values::F64(v) => v.len(),
            Values::I8(v) => v.len(),
            Values::I16(v) => v.len(),
            Values::I32(v) => v.len(),
            Values::I64(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Publishes a stream on the network.
pub struct Outlet {
    lsl: Lsl,
    ptr: OutletPtr,
    channels: usize,
}

// SAFETY: an outlet is owned exclusively by this wrapper and liblsl allows
// using it from any thread; moving it between threads is fine.
unsafe impl Send for Outlet {}

impl Outlet {
    /// Creates an outlet. `chunk_size` 0 = liblsl's default; `max_buffered_s`
    /// = seconds of data kept for slow consumers (keep it small).
    pub fn new(
        info: &StreamInfo,
        chunk_size: i32,
        max_buffered_s: i32,
    ) -> Result<Outlet, LslError> {
        // SAFETY: `info.ptr` is a live streaminfo (liblsl copies it).
        let ptr = unsafe { (info.lsl.fns().create_outlet)(info.ptr, chunk_size, max_buffered_s) };
        if ptr.is_null() {
            return Err(LslError::Create("outlet"));
        }
        Ok(Outlet {
            lsl: info.lsl.clone(),
            ptr,
            channels: info.channel_count(),
        })
    }

    /// Pushes interleaved `f32` samples (`s0c0 s0c1 … s1c0 …`).
    /// `timestamp` is the time of the **last** sample in the chunk
    /// (`local_clock` seconds); liblsl derives the earlier ones from the
    /// nominal rate. `0.0` means "now".
    ///
    /// **Hot path:** no allocation.
    pub fn push_chunk_f32(&self, data: &[f32], timestamp: f64) -> Result<(), LslError> {
        if self.channels == 0 || !data.len().is_multiple_of(self.channels) {
            return Err(LslError::Argument);
        }
        // SAFETY: `data` is valid for `data.len()` floats for the whole call;
        // liblsl copies the samples before returning.
        let ec = unsafe {
            (self.lsl.fns().push_chunk_ftp)(
                self.ptr,
                data.as_ptr(),
                data.len() as c_ulong,
                timestamp,
                1,
            )
        };
        LslError::check(ec)
    }

    /// Pushes interleaved samples in their own value type, with one
    /// timestamp per sample (`local_clock` seconds), as a republisher needs
    /// (gaps and jitter of a recording are kept).
    ///
    /// **Hot path:** no allocation.
    pub fn push_chunk_stamped(&self, data: Values<'_>, timestamps: &[f64]) -> Result<(), LslError> {
        let n = data.len();
        if self.channels == 0 || n != timestamps.len() * self.channels {
            return Err(LslError::Argument);
        }
        if n == 0 {
            return Ok(());
        }
        let f = self.lsl.fns();
        let (out, ts, len) = (self.ptr, timestamps.as_ptr(), n as c_ulong);
        // SAFETY: `data` holds `n` values and `timestamps` `n / channels`
        // timestamps, both valid for the whole call; liblsl copies them
        // before returning. Each arm calls the function for exactly that
        // value type.
        let ec = unsafe {
            match data {
                Values::F32(v) => (f.push_chunk_ftnp)(out, v.as_ptr(), len, ts, 1),
                Values::F64(v) => (f.push_chunk_dtnp)(out, v.as_ptr(), len, ts, 1),
                Values::I64(v) => (f.push_chunk_ltnp)(out, v.as_ptr(), len, ts, 1),
                Values::I32(v) => (f.push_chunk_itnp)(out, v.as_ptr(), len, ts, 1),
                Values::I16(v) => (f.push_chunk_stnp)(out, v.as_ptr(), len, ts, 1),
                // i8 and c_char have the same size; only the sign
                // convention of `char` differs between platforms.
                Values::I8(v) => (f.push_chunk_ctnp)(out, v.as_ptr().cast::<c_char>(), len, ts, 1),
            }
        };
        LslError::check(ec)
    }

    /// Pushes string samples (`values`: interleaved, one per channel) with
    /// one timestamp per sample. Allocates (C strings); meant for marker
    /// streams.
    pub fn push_strings_stamped(
        &self,
        values: &[&str],
        timestamps: &[f64],
    ) -> Result<(), LslError> {
        if self.channels == 0 || values.len() != timestamps.len() * self.channels {
            return Err(LslError::Argument);
        }
        if values.is_empty() {
            return Ok(());
        }
        let owned = values
            .iter()
            .map(|s| cstring(s))
            .collect::<Result<Vec<_>, _>>()?;
        let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: `ptrs` holds `values.len()` valid C strings (kept alive by
        // `owned`) and `timestamps` the matching count; liblsl copies both.
        let ec = unsafe {
            (self.lsl.fns().push_chunk_strtnp)(
                self.ptr,
                ptrs.as_ptr(),
                ptrs.len() as c_ulong,
                timestamps.as_ptr(),
                1,
            )
        };
        LslError::check(ec)
    }

    /// Pushes one sample of a string stream (one string per channel).
    /// Allocates (C strings); meant for low-rate marker streams.
    pub fn push_strings(&self, values: &[&str], timestamp: f64) -> Result<(), LslError> {
        if values.len() != self.channels {
            return Err(LslError::Argument);
        }
        let owned = values
            .iter()
            .map(|s| cstring(s))
            .collect::<Result<Vec<_>, _>>()?;
        let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: `ptrs` holds `channels` valid C strings (kept alive by
        // `owned`) for the whole call; liblsl copies them.
        let ec =
            unsafe { (self.lsl.fns().push_sample_strtp)(self.ptr, ptrs.as_ptr(), timestamp, 1) };
        LslError::check(ec)
    }

    /// `true` if at least one inlet is connected.
    pub fn have_consumers(&self) -> bool {
        // SAFETY: `self.ptr` is a live outlet.
        unsafe { (self.lsl.fns().have_consumers)(self.ptr) != 0 }
    }
}

impl Drop for Outlet {
    fn drop(&mut self) {
        // SAFETY: we own `self.ptr` and it is destroyed exactly once, here.
        unsafe { (self.lsl.fns().destroy_outlet)(self.ptr) }
    }
}

// ---------------------------------------------------------------------------

/// Receives a stream. Use it from one thread (it is `Send`, not `Sync`).
pub struct Inlet {
    lsl: Lsl,
    ptr: InletPtr,
    channels: usize,
}

// SAFETY: an inlet is owned exclusively by this wrapper. liblsl allows using
// an inlet from another thread than the one that created it, as long as only
// one thread uses it at a time, which `&mut self` on the pull methods and the
// missing `Sync` guarantee.
unsafe impl Send for Inlet {}

impl Inlet {
    /// Subscribes to a stream. `max_buflen_s`: seconds liblsl buffers if we
    /// fall behind (AGENTS.md: a few seconds, never liblsl's default of
    /// minutes). `recover`: reconnect silently if the source restarts.
    pub fn new(info: &StreamInfo, max_buflen_s: i32, recover: bool) -> Result<Inlet, LslError> {
        // SAFETY: `info.ptr` is a live streaminfo; the inlet copies it.
        let ptr =
            unsafe { (info.lsl.fns().create_inlet)(info.ptr, max_buflen_s, 0, i32::from(recover)) };
        if ptr.is_null() {
            return Err(LslError::Create("inlet"));
        }
        Ok(Inlet {
            lsl: info.lsl.clone(),
            ptr,
            channels: info.channel_count(),
        })
    }

    /// Connects now (otherwise the first pull does), waiting up to `timeout_s`.
    pub fn open(&mut self, timeout_s: f64) -> Result<(), LslError> {
        let mut ec = 0;
        // SAFETY: `self.ptr` is a live inlet; `ec` is a valid out-pointer.
        unsafe { (self.lsl.fns().open_stream)(self.ptr, timeout_s, &mut ec) };
        LslError::check(ec)
    }

    /// Sets timestamp post-processing, see [`postprocessing`].
    pub fn set_postprocessing(&mut self, flags: u32) -> Result<(), LslError> {
        // SAFETY: `self.ptr` is a live inlet.
        LslError::check(unsafe { (self.lsl.fns().set_postprocessing)(self.ptr, flags) })
    }

    /// Pulls the samples that have arrived, up to as many as fit into both
    /// buffers (interleaved `data`, one timestamp per sample), waiting up to
    /// `timeout_s` for the first one. Returns the number of samples (0 on
    /// timeout).
    ///
    /// Two liblsl calls: one sample with the timeout, then the rest that is
    /// already there without waiting. (`lsl_pull_chunk_f` with a timeout
    /// waits until the buffers are *full*: 100 ms of data at a time with
    /// our buffers, so the view would advance in 100 ms steps.)
    ///
    /// **Hot path:** no allocation; liblsl writes straight into our buffers.
    pub fn pull_chunk_f32(
        &mut self,
        data: &mut [f32],
        timestamps: &mut [f64],
        timeout_s: f64,
    ) -> Result<usize, LslError> {
        let c = self.channels.max(1);
        let samples = (data.len() / c).min(timestamps.len());
        if samples == 0 {
            return Ok(0);
        }
        let mut ec = 0;
        // SAFETY: `data` holds at least `c` values (samples ≥ 1) and stays
        // borrowed (exclusively) for the whole call.
        let t = unsafe {
            (self.lsl.fns().pull_sample_f)(
                self.ptr,
                data.as_mut_ptr(),
                c as i32,
                timeout_s,
                &mut ec,
            )
        };
        LslError::check(ec)?;
        if t == 0.0 {
            return Ok(0);
        }
        timestamps[0] = t;
        let (data, timestamps) = (&mut data[c..], &mut timestamps[1..]);
        // SAFETY: as above; the sizes are those of the remaining buffers.
        let written = unsafe {
            (self.lsl.fns().pull_chunk_f)(
                self.ptr,
                data.as_mut_ptr(),
                timestamps.as_mut_ptr(),
                ((samples - 1) * c) as c_ulong,
                (samples - 1) as c_ulong,
                0.0,
                &mut ec,
            )
        };
        LslError::check(ec)?;
        Ok(1 + written as usize / c)
    }

    /// Pulls one sample of a string stream (one string per channel) into
    /// `out` (cleared first), waiting up to `timeout_s`. Returns its
    /// timestamp, or `None` on timeout. Allocates; meant for low-rate marker
    /// streams. Invalid UTF-8 is replaced, not an error.
    pub fn pull_sample_strings(
        &mut self,
        out: &mut Vec<String>,
        timeout_s: f64,
    ) -> Result<Option<f64>, LslError> {
        out.clear();
        let mut ptrs: Vec<*mut c_char> = vec![std::ptr::null_mut(); self.channels.max(1)];
        let mut ec = 0;
        // SAFETY: `ptrs` has room for `ptrs.len()` pointers, which liblsl
        // fills with strings it allocates (or leaves null on timeout).
        let ts = unsafe {
            (self.lsl.fns().pull_sample_str)(
                self.ptr,
                ptrs.as_mut_ptr(),
                ptrs.len() as i32,
                timeout_s,
                &mut ec,
            )
        };
        for p in ptrs {
            if p.is_null() {
                continue;
            }
            // SAFETY: liblsl returned a NUL-terminated string that stays
            // valid until we free it, right after copying it.
            out.push(
                unsafe { std::ffi::CStr::from_ptr(p) }
                    .to_string_lossy()
                    .into_owned(),
            );
            // SAFETY: allocated by liblsl for us; freed exactly once, here.
            unsafe { (self.lsl.fns().destroy_string)(p) };
        }
        LslError::check(ec)?;
        Ok((ts != 0.0).then_some(ts))
    }

    /// The stream's full metadata, including `<desc>` (channel labels,
    /// …), waiting up to `timeout_s`. Blocks: call it from the ingest
    /// thread, never from the UI thread.
    pub fn full_info(&mut self, timeout_s: f64) -> Result<StreamInfo, LslError> {
        let mut ec = 0;
        // SAFETY: `self.ptr` is a live inlet; `ec` is a valid out-pointer.
        let ptr = unsafe { (self.lsl.fns().get_fullinfo)(self.ptr, timeout_s, &mut ec) };
        LslError::check(ec)?;
        if ptr.is_null() {
            return Err(LslError::Create("stream info"));
        }
        // The returned info is a new object that we own: `StreamInfo`'s
        // `Drop` destroys it.
        Ok(StreamInfo {
            lsl: self.lsl.clone(),
            ptr,
        })
    }

    /// Current clock offset of the source relative to this machine
    /// (seconds; add to remote timestamps).
    pub fn time_correction(&mut self, timeout_s: f64) -> Result<f64, LslError> {
        let mut ec = 0;
        // SAFETY: `self.ptr` is a live inlet; `ec` is a valid out-pointer.
        let v = unsafe { (self.lsl.fns().time_correction)(self.ptr, timeout_s, &mut ec) };
        LslError::check(ec)?;
        Ok(v)
    }
}

impl Drop for Inlet {
    fn drop(&mut self) {
        // SAFETY: we own `self.ptr` and it is destroyed exactly once, here.
        unsafe { (self.lsl.fns().destroy_inlet)(self.ptr) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_required_fields_are_filled_in_before_desc() {
        let xml = "<info><name>n</name><uid></uid><version/>\
                   <desc><uid>inside desc, untouched</uid></desc></info>";
        let done = complete_info_xml(xml);
        let head = &done[..done.find("<desc").expect("desc kept")];
        for (tag, value) in REQUIRED_FIELDS {
            assert_eq!(head.matches(&format!("<{tag}>")).count(), 1, "{tag}");
            assert!(head.contains(&format!("<{tag}>{value}</{tag}>")), "{tag}");
        }
        assert!(done.ends_with("<desc><uid>inside desc, untouched</uid></desc></info>"));
        // Filled fields stay as they are.
        let full = complete_info_xml(&done.replace("replaced-by-the-outlet", "abc"));
        assert!(full.contains("<uid>abc</uid>"));
        // Without <desc>: inserted before </info>.
        assert!(
            complete_info_xml("<info><name>n</name></info>").ends_with("</v6service_port></info>")
        );
    }
}

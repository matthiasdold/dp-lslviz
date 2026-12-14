//! The raw C interface of liblsl: opaque handle types and the function table.
//!
//! Every signature here is copied from liblsl 1.17's headers
//! (`include/lsl/{common,streaminfo,xml,outlet,inlet,resolver}.h`). Nothing
//! outside this crate sees these types.

use std::ffi::{c_char, c_ulong, c_void};
use std::path::Path;

use libloading::Library;

use crate::LslError;

/// `lsl_streaminfo`, `lsl_outlet`, … are pointers to structs that only
/// liblsl knows. `*mut c_void` is Rust's "pointer to something opaque".
pub type InfoPtr = *mut c_void;
pub type OutletPtr = *mut c_void;
pub type InletPtr = *mut c_void;
pub type XmlPtr = *mut c_void;

/// The C functions we use, as plain function pointers.
///
/// `unsafe extern "C" fn(...)` is the type of a C function: calling it is
/// `unsafe` because the compiler can't check the C side.
pub struct Fns {
    pub library_version: unsafe extern "C" fn() -> i32,
    pub protocol_version: unsafe extern "C" fn() -> i32,
    pub local_clock: unsafe extern "C" fn() -> f64,

    pub create_streaminfo: unsafe extern "C" fn(
        name: *const c_char,
        type_: *const c_char,
        channel_count: i32,
        nominal_srate: f64,
        channel_format: i32,
        source_id: *const c_char,
    ) -> InfoPtr,
    pub destroy_streaminfo: unsafe extern "C" fn(InfoPtr),
    /// Parses a complete stream description (as recorded in XDF headers).
    pub streaminfo_from_xml: unsafe extern "C" fn(xml: *const c_char) -> InfoPtr,
    pub get_name: unsafe extern "C" fn(InfoPtr) -> *const c_char,
    pub get_type: unsafe extern "C" fn(InfoPtr) -> *const c_char,
    pub get_channel_count: unsafe extern "C" fn(InfoPtr) -> i32,
    pub get_nominal_srate: unsafe extern "C" fn(InfoPtr) -> f64,
    pub get_channel_format: unsafe extern "C" fn(InfoPtr) -> i32,
    pub get_source_id: unsafe extern "C" fn(InfoPtr) -> *const c_char,
    pub get_hostname: unsafe extern "C" fn(InfoPtr) -> *const c_char,
    pub get_uid: unsafe extern "C" fn(InfoPtr) -> *const c_char,
    pub get_desc: unsafe extern "C" fn(InfoPtr) -> XmlPtr,
    pub append_child: unsafe extern "C" fn(XmlPtr, *const c_char) -> XmlPtr,
    pub append_child_value: unsafe extern "C" fn(XmlPtr, *const c_char, *const c_char) -> XmlPtr,
    pub child: unsafe extern "C" fn(XmlPtr, name: *const c_char) -> XmlPtr,
    pub next_sibling_n: unsafe extern "C" fn(XmlPtr, name: *const c_char) -> XmlPtr,
    pub child_value_n: unsafe extern "C" fn(XmlPtr, name: *const c_char) -> *const c_char,
    pub empty: unsafe extern "C" fn(XmlPtr) -> i32,

    pub create_outlet:
        unsafe extern "C" fn(info: InfoPtr, chunk_size: i32, max_buffered: i32) -> OutletPtr,
    pub destroy_outlet: unsafe extern "C" fn(OutletPtr),
    pub push_chunk_ftp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const f32,
        data_elements: c_ulong,
        timestamp: f64,
        pushthrough: i32,
    ) -> i32,
    // Chunk pushes with one timestamp per sample, one per value type
    // (`tnp`: timestamp array, pushthrough flag). `data_elements` counts
    // values (samples × channels).
    pub push_chunk_ftnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const f32,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    pub push_chunk_dtnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const f64,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    pub push_chunk_ltnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const i64,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    pub push_chunk_itnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const i32,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    pub push_chunk_stnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const i16,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    /// `char` in C: `c_char` is `i8` on x86 but `u8` on ARM Linux.
    pub push_chunk_ctnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const c_char,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    pub push_chunk_strtnp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const *const c_char,
        data_elements: c_ulong,
        timestamps: *const f64,
        pushthrough: i32,
    ) -> i32,
    pub push_sample_strtp: unsafe extern "C" fn(
        out: OutletPtr,
        data: *const *const c_char,
        timestamp: f64,
        pushthrough: i32,
    ) -> i32,
    pub have_consumers: unsafe extern "C" fn(OutletPtr) -> i32,

    pub resolve_all:
        unsafe extern "C" fn(buffer: *mut InfoPtr, buffer_elements: u32, wait_time: f64) -> i32,

    pub create_inlet: unsafe extern "C" fn(
        info: InfoPtr,
        max_buflen: i32,
        max_chunklen: i32,
        recover: i32,
    ) -> InletPtr,
    pub destroy_inlet: unsafe extern "C" fn(InletPtr),
    pub open_stream: unsafe extern "C" fn(InletPtr, timeout: f64, ec: *mut i32),
    pub set_postprocessing: unsafe extern "C" fn(InletPtr, flags: u32) -> i32,
    pub pull_chunk_f: unsafe extern "C" fn(
        inlet: InletPtr,
        data_buffer: *mut f32,
        timestamp_buffer: *mut f64,
        data_buffer_elements: c_ulong,
        timestamp_buffer_elements: c_ulong,
        timeout: f64,
        ec: *mut i32,
    ) -> c_ulong,
    /// Returns the sample's timestamp, 0.0 if none arrived in time.
    pub pull_sample_f: unsafe extern "C" fn(
        inlet: InletPtr,
        buffer: *mut f32,
        buffer_elements: i32,
        timeout: f64,
        ec: *mut i32,
    ) -> f64,
    /// Returns the sample's timestamp, 0.0 if none arrived in time. Fills
    /// `buffer` with strings that liblsl allocated: free each with
    /// `destroy_string`.
    pub pull_sample_str: unsafe extern "C" fn(
        inlet: InletPtr,
        buffer: *mut *mut c_char,
        buffer_elements: i32,
        timeout: f64,
        ec: *mut i32,
    ) -> f64,
    pub destroy_string: unsafe extern "C" fn(*mut c_char),
    pub time_correction: unsafe extern "C" fn(InletPtr, timeout: f64, ec: *mut i32) -> f64,
    pub get_fullinfo: unsafe extern "C" fn(InletPtr, timeout: f64, ec: *mut i32) -> InfoPtr,
}

/// Looks up one function. `T` must be the exact C signature.
///
/// # Safety
/// The caller guarantees that `T` matches the C declaration of `name`.
unsafe fn sym<T: Copy>(lib: &Library, path: &Path, name: &str) -> Result<T, LslError> {
    let mut cname = name.as_bytes().to_vec();
    cname.push(0); // C needs a NUL-terminated name
    // SAFETY: forwarded from this function's contract (T matches the C type).
    let symbol = unsafe { lib.get::<T>(&cname) }.map_err(|_| LslError::MissingSymbol {
        path: path.to_path_buf(),
        symbol: name.to_string(),
    })?;
    // `*symbol` copies the function pointer out of the `Symbol` wrapper. It
    // stays valid as long as `lib` is loaded; `Lsl` keeps both together and
    // never unloads the library while any handle (Arc) is alive.
    Ok(*symbol)
}

impl Fns {
    pub fn load(lib: &Library, path: &Path) -> Result<Fns, LslError> {
        // SAFETY: every function-pointer type in `Fns` was transcribed from the
        // liblsl 1.17 C headers (see module docs): same argument order, and
        // `int32_t`→i32, `uint32_t`→u32, `unsigned long`→c_ulong,
        // `double`→f64, `const char*`→*const c_char, handles→*mut c_void,
        // enums (`lsl_channel_format_t`, `lsl_processing_options_t`)→i32/u32.
        unsafe {
            Ok(Fns {
                library_version: sym(lib, path, "lsl_library_version")?,
                protocol_version: sym(lib, path, "lsl_protocol_version")?,
                local_clock: sym(lib, path, "lsl_local_clock")?,
                create_streaminfo: sym(lib, path, "lsl_create_streaminfo")?,
                destroy_streaminfo: sym(lib, path, "lsl_destroy_streaminfo")?,
                streaminfo_from_xml: sym(lib, path, "lsl_streaminfo_from_xml")?,
                get_name: sym(lib, path, "lsl_get_name")?,
                get_type: sym(lib, path, "lsl_get_type")?,
                get_channel_count: sym(lib, path, "lsl_get_channel_count")?,
                get_nominal_srate: sym(lib, path, "lsl_get_nominal_srate")?,
                get_channel_format: sym(lib, path, "lsl_get_channel_format")?,
                get_source_id: sym(lib, path, "lsl_get_source_id")?,
                get_hostname: sym(lib, path, "lsl_get_hostname")?,
                get_uid: sym(lib, path, "lsl_get_uid")?,
                get_desc: sym(lib, path, "lsl_get_desc")?,
                append_child: sym(lib, path, "lsl_append_child")?,
                append_child_value: sym(lib, path, "lsl_append_child_value")?,
                child: sym(lib, path, "lsl_child")?,
                next_sibling_n: sym(lib, path, "lsl_next_sibling_n")?,
                child_value_n: sym(lib, path, "lsl_child_value_n")?,
                empty: sym(lib, path, "lsl_empty")?,
                create_outlet: sym(lib, path, "lsl_create_outlet")?,
                destroy_outlet: sym(lib, path, "lsl_destroy_outlet")?,
                push_chunk_ftp: sym(lib, path, "lsl_push_chunk_ftp")?,
                push_sample_strtp: sym(lib, path, "lsl_push_sample_strtp")?,
                push_chunk_ftnp: sym(lib, path, "lsl_push_chunk_ftnp")?,
                push_chunk_dtnp: sym(lib, path, "lsl_push_chunk_dtnp")?,
                push_chunk_ltnp: sym(lib, path, "lsl_push_chunk_ltnp")?,
                push_chunk_itnp: sym(lib, path, "lsl_push_chunk_itnp")?,
                push_chunk_stnp: sym(lib, path, "lsl_push_chunk_stnp")?,
                push_chunk_ctnp: sym(lib, path, "lsl_push_chunk_ctnp")?,
                push_chunk_strtnp: sym(lib, path, "lsl_push_chunk_strtnp")?,
                have_consumers: sym(lib, path, "lsl_have_consumers")?,
                resolve_all: sym(lib, path, "lsl_resolve_all")?,
                create_inlet: sym(lib, path, "lsl_create_inlet")?,
                destroy_inlet: sym(lib, path, "lsl_destroy_inlet")?,
                open_stream: sym(lib, path, "lsl_open_stream")?,
                set_postprocessing: sym(lib, path, "lsl_set_postprocessing")?,
                pull_chunk_f: sym(lib, path, "lsl_pull_chunk_f")?,
                pull_sample_f: sym(lib, path, "lsl_pull_sample_f")?,
                pull_sample_str: sym(lib, path, "lsl_pull_sample_str")?,
                destroy_string: sym(lib, path, "lsl_destroy_string")?,
                time_correction: sym(lib, path, "lsl_time_correction")?,
                get_fullinfo: sym(lib, path, "lsl_get_fullinfo")?,
            })
        }
    }
}

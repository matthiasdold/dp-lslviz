//! # lslviz-lsl
//!
//! The **only** crate that talks to liblsl. Every other crate uses the safe types
//! exported from here and never sees a raw pointer or a liblsl handle.
//!
//! ```text
//! let lsl = Lsl::load(None)?;                       // find + load liblsl
//! let info = StreamInfo::new(&lsl, "EEG", "EEG", 64, 1000.0, ChannelFormat::Float32, "src")?;
//! let outlet = Outlet::new(&info, 0, 10)?;           // publish
//! outlet.push_chunk_f32(&samples, 0.0)?;
//!
//! for info in lslviz_lsl::resolve_all(&lsl, 1.0)? {  // discover
//!     let mut inlet = Inlet::new(&info, 5, true)?;    // subscribe
//!     let n = inlet.pull_chunk_f32(&mut data, &mut ts, 0.2)?;
//! }
//! ```
//!
//! ## How liblsl is found
//! We do **not** compile liblsl (no CMake or C++ toolchain needed). At runtime we
//! load the official prebuilt shared library (`lsl.dll` / `liblsl.dylib` /
//! `liblsl.so`, installed by `cargo fetch-liblsl`) and look up the C functions
//! we need (`libloading`). The app therefore starts even if liblsl is missing
//! and can show a clear error instead of failing to launch. Search order:
//! see [`Lsl::load`].
//!
//! ## Why `unsafe` is allowed here
//! Calling C functions is `unsafe` in Rust: the compiler can't check what C code
//! does with our pointers. This crate is where those calls are wrapped in
//! functions that *are* safe to call. Every `unsafe` block must carry a
//! `// SAFETY:` comment explaining why that call is sound.
//! (Python analogy: `ctypes`. Here the compiler makes us write down the
//! assumptions that `ctypes` leaves implicit.)
#![allow(unsafe_code)]

mod error;
mod ffi;
mod library;
mod stream;

pub use error::LslError;
pub use library::{LIBRARY_ENV_VAR, Lsl};
pub use stream::{
    ChannelDesc, ChannelFormat, Inlet, Outlet, StreamInfo, Values, postprocessing, resolve_all,
};

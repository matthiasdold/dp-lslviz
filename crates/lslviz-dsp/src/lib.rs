//! # lslviz-dsp
//!
//! Signal processing that runs inside the ingest pass (filters, CAR) or on the
//! spectral thread (PSD, STFT).
//!
//! - [`biquad`]: second-order IIR sections (Butterworth high-/low-pass,
//!   notch), processing all channels of an interleaved sample together
//!   (SIMD friendly).
//! - [`comb`]: the mains notch with all harmonics in one filter, used when
//!   `fs / f0` is an integer. It keeps DC.
//! - [`chain`]: a stream's filters: CAR → high-pass → low-pass → notch, on
//!   interleaved chunks, in place. [`FilterSpec`] is the setting,
//!   [`Chain`] the running filter.
//!
//! Planned (M10): `spectral`: incremental Welch PSD and STFT on downsampled
//! data (≤ ~200 Hz).
//!
//! **Dependency rule:** pure Rust, works on plain `&[f32]` / `&mut [f32]` slices.
//! It knows nothing about LSL, files or the GUI.

pub mod biquad;
pub mod chain;
pub mod comb;

pub use chain::{Chain, FilterSpec, Notch, NotchPlan, SpecError};

// Tests of this crate run with a counting allocator so they can check that
// hot paths don't allocate (see `lslviz-testutil`).
#[cfg(test)]
#[global_allocator]
static ALLOC: lslviz_testutil::CountingAlloc = lslviz_testutil::CountingAlloc;

//! # lslviz-dsp
//!
//! Signal processing that runs inside the ingest pass (filters, CAR) or on the
//! spectral thread (PSD, STFT).
//!
//! Planned modules (milestones M9 and M10):
//! - `biquad`: IIR biquad cascades for high-pass and band-pass, processing all
//!   channels of an interleaved sample together (SIMD friendly).
//! - `notch`: mains notch including harmonics. A comb filter when `fs / f0` is
//!   an integer, otherwise a biquad cascade up to a harmonic limit. Mains
//!   frequency is 50 or 60 Hz, chosen by the user.
//! - `car`: common average reference with a channel include mask.
//! - `spectral`: incremental Welch PSD and STFT on downsampled data (≤ ~200 Hz).
//!
//! **Dependency rule:** pure Rust, works on plain `&[f32]` / `&mut [f32]` slices.
//! It knows nothing about LSL, files or the GUI.

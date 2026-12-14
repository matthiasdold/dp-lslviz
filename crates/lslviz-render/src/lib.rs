//! # lslviz-render
//!
//! Turns a stream's history into pixels, touching as little as possible
//! per frame.
//!
//! - [`columns`]: the per-tile **column cache** ([`ColumnCache`]): one
//!   min/max span per channel and pixel column, kept between frames in a
//!   ring, so a scrolling view computes only its new columns. Pure Rust,
//!   no GPU; also feeds auto-gain, hover read-outs and the CPU fallback.
//! - [`gpu`]: the **wgpu trace renderer** ([`TraceRenderer`],
//!   [`TileTraces`]): a GPU copy of each cache ring in a texture, updated
//!   with the new columns only, and drawn with one draw call per tile.
//!   Within wgpu's downlevel limits (no storage buffers in vertex shaders,
//!   no compute), so it runs on the GL backend and on software adapters.
//!
//! Knows nothing about egui: the app wraps [`TileDraw`] in egui's paint
//! callback.

pub mod columns;
pub mod gpu;

pub use columns::{ColumnCache, LiveWindow};
pub use gpu::{Lane, TileDraw, TileTraces, TraceRenderer, View, plot_size_px, sweep_shift};

// Tests of this crate run with a counting allocator so they can check that
// hot paths don't allocate (see `lslviz-testutil`).
#[cfg(test)]
#[global_allocator]
static ALLOC: lslviz_testutil::CountingAlloc = lslviz_testutil::CountingAlloc;

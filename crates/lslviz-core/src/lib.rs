//! # lslviz-core
//!
//! The heart of the viewer: where samples live after ingest, and how the
//! renderer asks for them.
//!
//! - [`store`]: the history of one stream. One contiguous `f32` ring per
//!   channel plus an incremental min/max level-of-detail pyramid, written by
//!   exactly one [`Writer`] (the ingest thread) and read by any number of
//!   [`Reader`]s that never block it.
//! - [`planes`]: the two planes of a stream, raw and filtered, each a
//!   complete store ([`Planes`], [`PlanesReader`], [`Plane`]).
//! - [`gaps`]: counts lost and repeated samples of a regular stream from
//!   its raw timestamps ([`GapCounter`]).
//! - [`query`]: reduces a sample range to one min/max pair per pixel column
//!   ([`Reader::columns`]). This is the only data the renderer ever sees.
//! - [`markers`]: the recent `(time, label)` events of a marker stream,
//!   in a fixed lock-free ring ([`MarkerWriter`], [`MarkerLog`]).
//! - [`time`]: sample index ↔ `f64` time on this machine's clock, from
//!   sparse anchors (`t = t_k + (n − n_k) / rate`), never one timestamp per
//!   sample ([`TimeWriter`], [`TimeMap`]).
//!
//! Everything here works in **absolute sample indices** (`u64`, counted from
//! the first sample of the stream), never in time. That keeps the hot paths
//! free of floating-point time and makes column boundaries stable.
//!
//! **Dependency rule:** pure Rust. No GUI, no liblsl, no file I/O. That keeps
//! it fast to compile, and testable and benchmarkable on any machine.

pub mod gaps;
pub mod markers;
mod minmax;
pub mod planes;
pub mod query;
pub mod store;
pub mod time;

pub use gaps::GapCounter;
pub use markers::{MarkerLog, MarkerWriter};
pub use minmax::MinMax;
pub use planes::{Plane, Planes, PlanesReader};
pub use store::{Reader, Rewrites, Writer};
pub use time::{TimeMap, TimeWriter};

// Tests of this crate run with a counting allocator so they can check that
// hot paths don't allocate (see `lslviz-testutil`).
#[cfg(test)]
#[global_allocator]
static ALLOC: lslviz_testutil::CountingAlloc = lslviz_testutil::CountingAlloc;

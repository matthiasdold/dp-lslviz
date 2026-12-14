# AGENTS.md: dp-lslviz

A high-performance visualizer for live LSL streams and XDF files, written in Rust.
It must run on Linux, Windows and macOS. Recording and analysis are out of scope.

## Context
- **The maintainer is learning Rust** and knows Python well. See "Code style" below.
- Design docs live in `docs/`: `01 Brainstorm.md` now, `02 Architecture.md` once it is
  written. `docs/` is a symlink to the maintainer's notes and may be missing in a clone.
  If it is missing, ask for the docs; don't guess.
- If a task would break a rule in this file, stop and say so. Don't work around the rule.

## Targets (acceptance criteria)
- Sustain 100 ch @ 22 kHz float32 with zero dropped samples, plus slower streams at the
  same time (for example 64 ch @ 1 kHz and a marker stream). Each stream has its own rate.
- Up to 20 s of live history per stream. For the 22 kHz stream that is about 176 MB raw.
- Render at the display refresh rate. The UI thread may spend at most about 4 ms of CPU per frame.
- Use the GPU when one is present. Still work with no GPU, through a software adapter.

## Architecture invariants
- No async runtimes (`tokio`, `async-std`) on the ingest, DSP or render paths. Use
  dedicated OS threads.
- No blocking locks (`Mutex`, `RwLock`) on the ingest, DSP or render paths.
  - To hand chunks from one thread to another, use lock-free SPSC queues (`rtrb`).
  - For history that several readers use (scrollback, several views, PSD/TFR), use
    single-writer ring buffers that publish progress through an atomic counter. Readers
    never block the writer.
- Touch each sample once, at ingest: convert to `f32`, apply CAR and filters (on the
  interleaved data), de-interleave into channel-major storage, update the min/max pyramid.
- Data flow:
  - Main path: `ingest (LSL)` → `dsp` → `store (ring + LOD pyramid)` → `query (min/max columns)` → `render`.
  - XDF playback is re-published as LSL streams and enters through `ingest`.
  - PSD and TFR views read from `store`.
- The UI thread never blocks: no I/O, no liblsl calls, no waiting on other threads.
- Time is `f64` on the CPU. Never send absolute timestamps to the GPU; send only small
  values relative to the view. Regular-rate streams keep timestamps per chunk (anchors),
  never one per sample.

## Hot-path performance rules
The hot paths are: LSL pull loops, DSP sample loops, the pyramid and decimation, column
queries and GPU uploads. egui UI code is **not** a hot path, because it allocates every
frame by design.
- No heap allocations in hot paths. Allocate at setup and reuse the buffers.
  - These allocate: `vec![]`, `Vec::with_capacity`, `push` past capacity, `collect`,
    `to_vec`, `format!`/`String`, `Box::new`, and `.clone()` of heap-owning types.
  - These don't: `Vec::new()`, `Arc::clone`.
- Back every hot-path function with a test that runs it under `assert_no_alloc` (or a
  counting allocator). A hot-path function without such a test is not finished.
- Store signal data channel-major: one contiguous `f32` slice per channel. Never
  `Vec<Vec<f32>>`, and never a struct per sample.
- Always use min/max bucket decimation before data reaches the renderer. Never keep
  every Nth sample.
- Prefer safe iterators and `chunks_exact` over manual indexing, so the compiler can remove
  bounds checks.
- `unsafe` is allowed in only two places:
  - The liblsl FFI crate. Every block needs a `// SAFETY:` comment.
  - Elsewhere, only if a benchmark shows a gain above 15 %. The crate must then opt out
    with `#![allow(unsafe_code)]` and a comment explaining why.

## Rendering
- Must work on wgpu's fallback or software adapters (lavapipe/llvmpipe, WARP) and on its
  GL backend.
  - Required features stay within wgpu's downlevel defaults: no storage buffers in vertex
    shaders and no compute shaders.
  - GPU-only speed-ups need a capability check and a fallback.
- Changes to gain, offset or colour update uniforms. Never re-upload signal data for them.
  When the view scrolls, upload only the new columns.

## Cross-platform guardrails
- XDF parsing: always decode explicitly as little-endian (`from_le_bytes`).
- OS-specific APIs only in `#[cfg(target_os = "...")]` modules, each with a fallback.
- All liblsl FFI lives in one crate behind a safe API. No other crate uses liblsl types.
  How liblsl is linked (built from source, or a `.dll`/`.dylib`/`.so` loaded at runtime)
  is decided in the architecture doc. Don't change it without discussion.
- Use `Path`/`PathBuf` everywhere. Never hardcode path separators.
- Don't rely on how precisely `sleep` wakes up (Windows' default timer resolution is about
  15.6 ms). Pace playback and republishing against clock deadlines, not fixed sleeps.

## Code style (the maintainer is learning Rust)
- Prefer plain, readable Rust over clever Rust. Explain macros, complex generics and
  trait-object designs before using them.
- When you introduce a concept that isn't obvious (lifetimes, generics vs `dyn Trait`,
  atomics and memory ordering, interior mutability, `unsafe`, FFI):
  - add a short comment in the code explaining *why*;
  - mention it in your summary, with a Python analogy where one helps.
- New dependency: say why it's needed and what it costs (compile time, size, platform
  support).
- Errors: `thiserror` in library crates, `anyhow` in binaries. No `unwrap()` in library
  code outside tests. Use `expect("why this cannot fail")` only for real invariants.

## Verification
- Before finishing any task, run:
  `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- Never optimize speculatively. For any change made for performance:
  1. Run the relevant Criterion benchmark or the stress test, always in `--release`, and
     record the baseline.
  2. Make the change.
  3. Report the numbers before and after.
- Stress tests:
  - Main: synthetic 100 ch @ 22 kHz float32 + 64 ch @ 1 kHz + a marker stream.
  - Secondary: 256 ch @ 2 kHz, which stresses per-channel overhead.
- Benchmarks exist from milestone M4 on. Before that, state what you would measure.

## Workspace layout
Planned layout: see `docs/01 Brainstorm.md` §6. Update this section whenever a crate is
added.

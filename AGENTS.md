# AGENTS.md: dp-lslviz

A high-performance visualizer for live LSL streams and XDF files, written in Rust.
It must run on Linux, Windows and macOS. Recording and analysis are out of scope.

## Context
- **The maintainer is learning Rust** and knows Python well. See "Code style" below.
- The maintainer's design notes (`01 Brainstorm.md`, `02 Architecture.md`, `UI.md`,
  `03 Publishing.md`) are **private** and not part of this repository. Locally they sit in
  `obsdocs/` (a symlink, excluded from git), missing in any clone. If you need them and
  they're missing, ask; don't guess. Never copy content from them into tracked files
  without being asked.
- `docs/` holds the **public** documentation site (Zensical, `zensical.toml`, published to
  GitHub Pages by `.github/workflows/docs.yml`). Keep it in step with user-visible changes.
- If a task would break a rule in this file, stop and say so. Don't work around the rule.

## Targets (acceptance criteria)
- Sustain 100 ch @ 22 kHz float32 with zero dropped samples, plus slower streams at the
  same time (for example 64 ch @ 1 kHz and a marker stream). Each stream has its own rate.
- Up to 20 s of live history per stream, in two planes: raw and filtered. For the
  22 kHz stream that is about 176 MB of samples per plane.
- Render at the display refresh rate. The UI thread may spend at most about 4 ms of CPU per frame.
- Use the GPU when one is present. Still work with no GPU, through a software adapter.
- Light footprint: see the next section. It ranks above smoothness. If the two
  conflict, drop frames, never samples and never the recording software's CPU time.

## Light footprint (we run next to recording software)
The viewer usually runs on the same machine as amplifier drivers and recording
software (for example LabRecorder). Starving them can lose data that can't be recorded
again. CPU time, memory, wakeups and GPU time are budgets, just like fps.

These are initial targets at the main stress load (see Verification), refined in the
architecture doc:
- **Ingest + DSP:** ≤ 10 % of one core for the 22 kHz stream, i.e. ≤ 45 ns (≈ 130 cycles at 3 GHz) per channel value (100 ch × 22 kHz = 2.2 M values/s).
- **Whole process with a GPU:** ≤ 25 % of one core on average, including UI, render
  and spectra.
- **Memory:** ≤ 560 MB resident at maximum settings (2 planes × (≈ 176 MB ring + 30 MB
  pyramid) + liblsl buffers + UI/GPU), ≤ 350 MB with `--raw-history 0`. Measured
  2026-12-14 with `monitor`: 504 MB and 283 MB. It must be **flat over hours**:
  no unbounded queues, caches or logs.

Rules:
- **Idle is close to zero CPU.** No busy-waiting and no spin loops.
  - Threads block: LSL pulls with a timeout, file reads.
  - Consumers of SPSC queues wake at their own pace (per frame; 10–20 Hz for spectra)
    or are woken (`unpark`) by the producer.
- **Redraw only when something changed** (new data in view, user input).
  - Minimized or hidden window: stop rendering and spectral work entirely; ingest
    continues.
  - Frame rate capped, configurable. Default 60 fps even on high-refresh displays,
    30 fps on a software adapter.
- **Never raise thread or process priority.**
  - Background work (spectra, discovery, file work, telemetry) runs at below-normal
    priority: the thread calls `lslviz_app::telemetry::background_thread()` first
    (`lslviz-os`). Ingest and playback pacing keep normal priority.
  - Thread pools are capped and never use every core by default.
- **GPU:** request `PowerPreference::LowPower` by default. An integrated GPU easily
  handles about 0.5 M vertices per frame. The high-performance adapter is opt-in (`WGPU_POWER_PREF=high`; egui's own default is high).
- **LSL:** set an inlet's `max_buflen` explicitly to a few seconds. We never need
  liblsl's default of minutes of buffering.
- **No disk I/O while running live**, except config and opt-in logs. Default log
  level is quiet: nothing per chunk or per frame.
- **Measure the footprint.** Telemetry shows the process's own CPU % and resident
  memory, and every stress-test report includes both next to fps and dropped samples.

## Architecture invariants
- No async runtimes (`tokio`, `async-std`) on the ingest, DSP or render paths. Use
  dedicated OS threads.
- No blocking locks (`Mutex`, `RwLock`) on the ingest, DSP or render paths.
  - To hand chunks from one thread to another, use lock-free SPSC queues (`rtrb`).
  - For history that several readers use (scrollback, several views, PSD/TFR), use
    single-writer ring buffers that publish progress through an atomic counter. Readers
    never block the writer.
- Touch each sample once, at ingest: convert to `f32`, store it in the raw plane, apply
  CAR and filters (on the interleaved data), de-interleave into channel-major storage,
  update the min/max pyramids. (The one exception is re-filtering after a filter change,
  below.)
- Data flow:
  - Main path: `ingest (LSL)` → `dsp` → `store (raw + filtered planes, each ring + LOD pyramid)` → `query (min/max columns)` → `render`.
  - XDF playback is re-published as LSL streams and enters through `ingest`. When
    playback pauses, the live view keeps scrolling.
  - PSD and TFR: the spectral thread reads the selected channels of the raw or the
    filtered plane, like any other reader. No copy on the ingest thread, no extra queue.
- **Two planes per stream** (`lslviz_core::Planes`): raw (as received, as `f32`) and
  filtered. Sample indices are the same in both, so a tile's raw/filtered toggle just
  reads the other plane.
  - The raw history is a per-machine setting (`--raw-history`, default = the filtered
    history; 0 = no raw plane, so readers get the filtered one).
  - Filter and CAR changes **re-filter the history from the raw plane** (M9). The ingest
    thread stays the only writer of both planes: it advances a rebuild cursor with at
    most a 25 % duty cycle (≤ 10 ms per chunk) while live data keeps flowing through a
    second instance of the new filter; once the cursor catches up, its filter state
    goes live (no seam). Without a raw plane, changes apply to new data only.
  - Filters are causal (forward only, as live), also when re-filtering: never a
    backward pass (`filtfilt`).
  - Never add a third full-rate copy for plotting: the pyramid and the per-tile column
    cache do that job.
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
  Currently: `lslviz_testutil::assert_no_alloc`, installed per test binary with
  `#[cfg(test)] #[global_allocator]`.
- Store signal data channel-major: one contiguous `f32` slice per channel. Never
  `Vec<Vec<f32>>`, and never a struct per sample.
- Always use min/max bucket decimation before data reaches the renderer. Never keep
  every Nth sample.
- Prefer safe iterators and `as_chunks::<N>()` / `chunks_exact` over manual indexing, so
  the compiler can remove bounds checks (`as_chunks` yields `[T; N]` arrays and measured
  2.2× faster than `chunks_exact` + `try_into` in the XDF decoder).
- `unsafe` is allowed in only four places:
  - The liblsl FFI crate. Every block needs a `// SAFETY:` comment.
  - `lslviz-os`: hand-declared OS functions (Windows kernel32, macOS libSystem, glibc)
    for CPU time, memory and thread priority. No dependencies. Every block needs a
    `// SAFETY:` comment; functions without pointer arguments are declared `safe fn`.
    Struct layouts are checked by size tests.
  - `lslviz-testutil` (dev-dependency only): the counting allocator, because implementing
    `GlobalAlloc` is `unsafe` by definition.
  - Elsewhere, only if a benchmark shows a gain above 15 %. The crate must then opt out
    with `#![allow(unsafe_code)]` and a comment explaining why. (Measured: an `UnsafeCell`
    ring would gain nothing over `AtomicU32`; see `tools/ingest-bench`.)

## Logging
- Libraries log through the `log` facade only (`log::debug!` … `log::error!`) and never
  install a backend. The binaries install `lslviz-log` first thing in `main`
  (`let _log = args.log.init();`, keep the guard alive) and flatten its `LogArgs` into
  their clap options: `--log-level`, `--log-tcp[=HOST:PORT]`, `--log-tcp-level`.
- Levels are Python's: DEBUG 10, INFO 20, WARNING 30 (`warn!`), ERROR 40, CRITICAL 50
  (`lslviz_log::critical!`, binaries only: "cannot continue"). Default: WARNING.
- `--log-tcp` sends records in Python's `logging.handlers.SocketHandler` format
  (default `localhost:9020`). Logging threads only queue (bounded, drops when full);
  one background thread owns the socket. Test receiver: `tools/log_receiver.py`.
- Log state changes only (stream lost/recovered, samples missing), never per chunk,
  per sample or per frame. Program output (tables, status lines) goes to stdout with
  `println!`; diagnostics go to the logger (stderr).
- A fatal error in `main` is logged as CRITICAL and returns `ExitCode::FAILURE`
  (not `std::process::exit`, which would skip flushing the TCP queue).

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
- All liblsl FFI lives in `lslviz-lsl` behind a safe API. No other crate uses liblsl
  types.
- **Decided:** liblsl is **loaded at runtime** from the official prebuilt
  `.dll`/`.dylib`/`.so` (`libloading`).
  - Never require CMake or a C++ toolchain. If a native build ever becomes
    unavoidable, use **meson**, not CMake, and discuss it first.
  - Release layout: the executable plus the official liblsl library side by side
    (zip/tar.gz; `.app` with `Contents/Frameworks` on macOS). Windows installs through a
    scoop bucket whose manifest also downloads the official liblsl release. Don't embed
    or statically link liblsl.
  - Releases: `.github/workflows/release.yml` on a `vX.Y.Z` tag builds a draft release
    (`--profile dist`); publishing it updates `bucket/dp-lslviz.json` (`scoop.yml`).
    Windows archives carry Microsoft's VC++ runtime DLLs next to `lsl.dll` (app-local,
    no admin rights needed); our own executables link the CRT statically
    (`.cargo/config.toml`). Steps: CONTRIBUTING.md "Making a release".
  - Loader search order: `settings.yaml` path → executable's folder (macOS:
    `../Frameworks`) → system search path.
  - Development: `cargo fetch-liblsl` once per machine. The liblsl version and SHA-256
    digests are pinned in `tools/fetch-liblsl`; never install an unverified download.
  - A missing liblsl is a clear error message in the app, not a crash at launch.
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
- Benchmarks (release builds, real signal from an XDF file given on the command line):
  - `cargo run --release -p xdf-inspect -- <file.xdf> --decode`: index and decode speed.
  - `cargo run --release -p ingest-bench -- <file.xdf> [--stream ID] [--channels N]`:
    store ingest, the `AtomicU32` vs plain-`f32` bound, and column queries.
  - Criterion benchmarks are added once the crate can be downloaded.

## Workspace layout
Update this section whenever a crate is added.

| Crate | Kind | Role | May depend on |
|---|---|---|---|
| `crates/lslviz-core` | lib | ring, pyramid, raw/filtered planes (+ in-place re-filter), column query, time mapping, marker log | nothing (pure Rust) |
| `crates/lslviz-dsp` | lib | biquads, comb notch, CAR, PSD/STFT on `f32` slices | nothing (pure Rust) |
| `crates/lslviz-xdf` | lib | XDF parsing, chunk index, clock sync; in-memory writer for test data | no liblsl, no GUI |
| `crates/lslviz-lsl` | lib | the only liblsl user (FFI, `unsafe` allowed) | `log` |
| `crates/lslviz-replay` | lib | XDF → paced LSL outlets: play clock, feeder, player thread (M8) | `lslviz-lsl`, `lslviz-xdf`, `log` |
| `crates/lslviz-render` | lib | per-tile column cache; wgpu trace renderer (column ring texture, one draw call per tile) | `lslviz-core`, `wgpu`, `bytemuck` (no egui) |
| `crates/lslviz-app` | lib `lslviz_app` + bins `dp-lslviz`, `dp-lslviz-cli` | eframe app: wires threads and crates together. Both bins call `lslviz_app::main()`; on Windows `dp-lslviz` is a GUI program (no console) and `dp-lslviz-cli` its console twin (elsewhere it only points to `dp-lslviz`) | all libs |
| `crates/lslviz-os` | lib | the process's own CPU time and resident memory, lower thread priority (Windows, Linux, macOS + fallback; `unsafe` allowed) | nothing |
| `crates/lslviz-log` | lib (binaries only) | logging backend: Python levels, stderr, Python TCP log protocol, `LogArgs` | `log`, `clap` |
| `crates/lslviz-testutil` | lib, **dev-only** | counting allocator for no-allocation tests (`unsafe` allowed) | nothing |
| `tools/synth-outlet` | bin | synthetic stress-test streams | `lslviz-lsl`, `lslviz-log` |
| `tools/xdf-inspect` | bin | lists XDF streams; index/decode benchmark | `lslviz-xdf` |
| `tools/xdf-replay` | bin | republishes an XDF file headless (`--speed`, `--loop`, `--streams`) | `lslviz-replay`, `lslviz-lsl`, `lslviz-log` |
| `tools/ingest-bench` | bin | store ingest + query benchmark on real XDF data | `lslviz-core`, `lslviz-xdf` |
| `tools/log_receiver.py` | script | prints TCP log records (Python stdlib only) | — |
| `tools/release/*.py` | scripts | release helpers for `release.yml`/`scoop.yml`: tag check + notes, third-party license collection, Scoop manifest (Python stdlib only) | — |
| `tools/fetch-liblsl` | bin (`cargo fetch-liblsl`) | downloads the pinned official liblsl, verifies SHA-256, copies it to `target/{debug,release}` | nothing (uses system `curl`/`tar`) |

- Library crates hold the logic and the tests. Binaries stay thin.
- Declare every dependency once in `[workspace.dependencies]`; members use
  `<name>.workspace = true`.
- Cargo warns about unused dependencies, so add each one when it is first needed.

## Repository rules
- Never commit `.xdf` or `.xdfz` files to `main`, not even with `git add -f`. Small
  CI fixtures may only go on a `develop` branch. Prefer test data generated in code.
- Commit or push only when the maintainer asks.

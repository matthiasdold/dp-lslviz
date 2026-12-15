//! # lslviz-os
//!
//! The few OS calls the viewer needs to watch and limit its own footprint
//! (AGENTS.md, "Light footprint"):
//!
//! - [`process_cpu_seconds`]: CPU time this process has used, for CPU %;
//! - [`resident_bytes`]: memory it holds in RAM right now;
//! - [`lower_current_thread_priority`]: lets background threads (spectra,
//!   discovery, file work) give way to the recorder and to our own ingest.
//!
//! Each OS has its own module, picked at compile time with `#[cfg]`, plus a
//! fallback for any other OS that reports "unknown" / `Unsupported`. Only
//! one of them is compiled into a given build.
//!
//! None of these allocate or block for long, but the Linux versions read
//! `/proc`, so call them from a background thread, never the UI thread.

// `unsafe` is allowed here (AGENTS.md: one of the listed exceptions). Calling
// an OS function declared by hand is `unsafe` in Rust: the compiler can't see
// the C side, so we promise that the declarations match the OS headers and
// that the pointers we pass are valid. Every such block carries a
// `// SAFETY:` comment saying why, and clippy enforces that (lint below).
// Functions without pointer arguments are declared `safe fn`, so calling
// them needs no `unsafe` block at all.
#![allow(unsafe_code)]
#![warn(clippy::undocumented_unsafe_blocks)]

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod other;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use other as imp;

/// User + system CPU time this process has used since it started, in
/// seconds, summed over all its threads. `None` if the OS doesn't tell.
///
/// CPU % over an interval = (difference of two readings) / (wall time) × 100,
/// in % of one core (so it can exceed 100 % on several cores).
pub fn process_cpu_seconds() -> Option<f64> {
    imp::process_cpu_seconds()
}

/// Memory of this process held in RAM right now, in bytes: the resident set
/// on Linux and macOS, the working set on Windows (what Task Manager calls
/// "Memory" is the private working set, usually a bit lower).
/// `None` if the OS doesn't tell.
pub fn resident_bytes() -> Option<u64> {
    imp::resident_bytes()
}

/// Lowers the scheduling priority of the **calling thread**, for background
/// work. It never raises anything (AGENTS.md: "Never raise thread or process
/// priority"), and no administrator rights are needed.
///
/// - Windows: `THREAD_PRIORITY_BELOW_NORMAL`, one step below normal.
/// - Linux: nice +10 for this thread only (Linux keeps a nice value per thread).
/// - macOS: quality-of-service class "utility".
///
/// The change lasts until the thread ends. An error only means the thread
/// keeps normal priority; callers log it and carry on.
pub fn lower_current_thread_priority() -> std::io::Result<()> {
    imp::lower_current_thread_priority()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Spins for `ms` milliseconds, so this process uses CPU time.
    fn busy(ms: u128) {
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < ms {
            x = std::hint::black_box(x.wrapping_add(1));
        }
    }

    #[test]
    fn cpu_time_grows_while_busy() {
        let before = process_cpu_seconds().expect("cpu time");
        busy(100);
        let after = process_cpu_seconds().expect("cpu time");
        // 100 ms of spinning; the clock may tick coarsely (Linux 10 ms,
        // Windows 15.6 ms), so only ask for a clear part of it.
        assert!(after - before > 0.04, "{before} → {after}");
        assert!(after < 1.0e6, "implausible CPU time {after}");
    }

    #[test]
    fn resident_memory_is_plausible() {
        let bytes = resident_bytes().expect("resident memory");
        // A test binary holds at least a megabyte, and not 64 GB.
        assert!((1 << 20..64 << 30).contains(&bytes), "{bytes} bytes");
    }

    #[test]
    fn resident_memory_grows_when_memory_is_touched() {
        let before = resident_bytes().expect("resident memory");
        // 64 MB, written so the pages are really in RAM.
        let block = std::hint::black_box(vec![1u8; 64 << 20]);
        let after = resident_bytes().expect("resident memory");
        drop(block);
        assert!(after >= before + (32 << 20), "{before} → {after}");
    }

    #[test]
    fn a_thread_can_lower_its_own_priority() {
        // In its own thread, so no other test runs at the lower priority.
        let result = std::thread::spawn(lower_current_thread_priority)
            .join()
            .expect("thread");
        result.expect("lower priority");
    }
}

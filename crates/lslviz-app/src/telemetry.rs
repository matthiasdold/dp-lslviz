//! The process's own footprint (AGENTS.md: "Measure the footprint").
//!
//! The OS calls themselves live in `lslviz-os` (Windows, Linux, macOS, and a
//! fallback that reports "unknown").

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Process CPU % and resident memory, refreshed once per second by a
/// background thread, so the UI thread never reads `/proc` itself (no I/O on
/// the UI thread). One wakeup per second costs nothing measurable.
pub struct Sampler {
    shared: Arc<Sampled>,
}

struct Sampled {
    cpu_percent: AtomicU64, // f64 bits; NaN = unknown
    resident: AtomicU64,    // bytes; 0 = unknown
    stop: AtomicBool,
}

impl Sampler {
    pub fn start() -> std::io::Result<Sampler> {
        let shared = Arc::new(Sampled {
            cpu_percent: AtomicU64::new(f64::NAN.to_bits()),
            resident: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let s = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("telemetry".into())
            .spawn(move || {
                background_thread();
                let mut cpu = CpuMeter::new();
                while !s.stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                    let pct = cpu.sample().unwrap_or(f64::NAN);
                    s.cpu_percent.store(pct.to_bits(), Ordering::Relaxed);
                    s.resident
                        .store(resident_bytes().unwrap_or(0), Ordering::Relaxed);
                }
            })?;
        Ok(Sampler { shared })
    }

    /// CPU use of the whole process in % of one core, if known.
    pub fn cpu_percent(&self) -> Option<f64> {
        let v = f64::from_bits(self.shared.cpu_percent.load(Ordering::Relaxed));
        (!v.is_nan()).then_some(v)
    }

    /// Resident memory in bytes, if known.
    pub fn resident_bytes(&self) -> Option<u64> {
        let v = self.shared.resident.load(Ordering::Relaxed);
        (v > 0).then_some(v)
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

/// Measures CPU use between calls of [`CpuMeter::sample`].
pub struct CpuMeter {
    last: Option<(Instant, f64)>,
}

impl CpuMeter {
    pub fn new() -> Self {
        CpuMeter {
            last: process_cpu_seconds().map(|c| (Instant::now(), c)),
        }
    }

    /// CPU use since the previous call, in % of one core.
    pub fn sample(&mut self) -> Option<f64> {
        let now = (Instant::now(), process_cpu_seconds()?);
        let (t0, c0) = self.last.replace(now)?;
        let wall = now.0.duration_since(t0).as_secs_f64();
        (wall > 0.0).then(|| (now.1 - c0) / wall * 100.0)
    }
}

pub use lslviz_os::{process_cpu_seconds, resident_bytes};

/// Lowers the calling thread's priority, for background work (spectra,
/// discovery, file work, this sampler). If the OS refuses, the thread just
/// keeps normal priority: logged once, at debug level.
pub fn background_thread() {
    if let Err(e) = lslviz_os::lower_current_thread_priority() {
        log::debug!("thread priority not lowered: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_meter_shows_a_busy_loop() {
        let mut m = CpuMeter::new();
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < 50 {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        let pct = m.sample().expect("cpu sample");
        assert!(pct > 20.0, "busy loop should show CPU use, got {pct}");
    }
}

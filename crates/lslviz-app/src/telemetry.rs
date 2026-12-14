//! The process's own footprint (AGENTS.md: "Measure the footprint").
//!
//! OS-specific code lives in `cfg`-gated functions with a fallback, as the
//! cross-platform rules require. Windows and macOS report `None` for now.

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

/// User + system CPU time of this process, in seconds.
#[cfg(target_os = "linux")]
fn process_cpu_seconds() -> Option<f64> {
    // /proc/self/stat: fields 14 and 15 are utime and stime in clock ticks.
    // The process name (field 2) may contain spaces, so split after its ')'.
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let mut fields = rest.split_whitespace().skip(11); // field 3 is the first here
    let utime: f64 = fields.next()?.parse().ok()?;
    let stime: f64 = fields.next()?.parse().ok()?;
    // Ticks are 1/100 s ("USER_HZ") on every Linux platform we target.
    Some((utime + stime) / 100.0)
}

#[cfg(not(target_os = "linux"))]
fn process_cpu_seconds() -> Option<f64> {
    None
}

/// Resident memory of this process in bytes.
#[cfg(target_os = "linux")]
pub fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

#[cfg(not(target_os = "linux"))]
pub fn resident_bytes() -> Option<u64> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_own_cpu_and_memory() {
        assert!(resident_bytes().is_some_and(|b| b > 1_000_000));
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

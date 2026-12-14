//! `dp-lslviz monitor`: the ingest path without a window, printing live
//! statistics once per second. The ingest itself is in [`crate::ingest`],
//! shared with the window.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::Result;
use lslviz_lsl::{Lsl, resolve_all};

use crate::ingest::{StreamMeta, Subscription};
use crate::telemetry::{CpuMeter, resident_bytes};

pub fn run(
    lsl: &Lsl,
    wait: f64,
    seconds: Option<f64>,
    history_s: f64,
    raw_history_s: f64,
) -> Result<()> {
    let mut streams = Vec::new();
    for info in resolve_all(lsl, wait)? {
        let meta = StreamMeta::of(&info);
        if meta.is_trace(&info) {
            streams.push(Subscription::start(
                lsl,
                info,
                meta,
                history_s,
                raw_history_s,
            )?);
        } else {
            log::info!(
                "skipping {} ({:?}, irregular rate): marker streams come with the viewer (M7)",
                meta.name,
                info.channel_format()
            );
        }
    }
    if streams.is_empty() {
        println!(
            "No regular numeric LSL streams found (waited {wait} s). Start one, e.g. `cargo run --release -p synth-outlet`."
        );
        return Ok(());
    }
    let store_mb: f64 = streams
        .iter()
        .map(|m| m.store.memory_bytes() as f64)
        .sum::<f64>()
        / 1e6;
    println!(
        "{} stream(s), {history_s} s filtered + {raw_history_s} s raw history each: \
         {store_mb:.0} MB of sample stores",
        streams.len()
    );
    print_loop(&streams, seconds);
    // Stop every thread and report the first error, if any.
    let mut result = Ok(());
    for s in streams {
        if let Err(e) = s.finish()
            && result.is_ok()
        {
            result = Err(e);
        }
    }
    result
}

fn print_loop(streams: &[Subscription], seconds: Option<f64>) {
    let start = Instant::now();
    let mut cpu = CpuMeter::new();
    // Per stream: samples, missing and backward steps at the last print.
    let mut prev: Vec<[u64; 3]> = vec![[0; 3]; streams.len()];
    let mut prev_t = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if streams.iter().any(Subscription::is_finished) {
            return; // an ingest thread stopped with an error; reported by the caller
        }
        let dt = prev_t.elapsed().as_secs_f64();
        prev_t = Instant::now();
        println!(
            "\n{:<24} {:>5} {:>9} {:>10} {:>12} {:>8} {:>6} {:>11} {:>10}",
            "stream",
            "ch",
            "rate Hz",
            "recv/s",
            "received",
            "missing",
            "back",
            "latency ms",
            "offset µs"
        );
        for (m, p) in streams.iter().zip(prev.iter_mut()) {
            let n = m.stats.samples.load(Ordering::Relaxed);
            let missing = m.stats.missing.load(Ordering::Relaxed);
            let back = m.stats.backsteps.load(Ordering::Relaxed);
            let [prev_n, prev_missing, prev_back] = *p;
            if missing > prev_missing {
                log::warn!(
                    "{}: {} samples missing in the last second ({missing} in total)",
                    m.meta.name,
                    missing - prev_missing
                );
            }
            if back > prev_back {
                log::warn!(
                    "{}: timestamps went backwards {} times in the last second",
                    m.meta.name,
                    back - prev_back
                );
            }
            let lost = if m.stats.lost.load(Ordering::Relaxed) {
                "  LOST"
            } else {
                ""
            };
            println!(
                "{:<24} {:>5} {:>9.1} {:>10.0} {:>12} {:>8} {:>6} {:>11.1} {:>10.1}{lost}",
                m.meta.name,
                m.meta.channels,
                m.meta.rate,
                (n - prev_n) as f64 / dt,
                n,
                missing,
                back,
                m.stats.latency() * 1e3,
                m.stats.offset() * 1e6,
            );
            *p = [n, missing, back];
        }
        let cpu_text = cpu.sample().map_or("n/a".into(), |c| format!("{c:.1} %"));
        let rss_text =
            resident_bytes().map_or("n/a".into(), |b| format!("{:.0} MB", b as f64 / 1e6));
        println!(
            "process: CPU {cpu_text} of one core, RSS {rss_text}, running {:.0} s",
            start.elapsed().as_secs_f64()
        );
        if seconds.is_some_and(|limit| start.elapsed().as_secs_f64() >= limit) {
            return;
        }
    }
}

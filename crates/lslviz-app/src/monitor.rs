//! `dp-lslviz monitor`: the ingest path without a window, printing live
//! statistics once per second. The ingest itself is in [`crate::ingest`],
//! shared with the window.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::Result;
use lslviz_dsp::{FilterSpec, Notch};
use lslviz_lsl::{Lsl, resolve_all};

use crate::ingest::{StreamMeta, Subscription};
use crate::spectral::{Handle, Kind, Request, Spectral};
use crate::telemetry::{CpuMeter, resident_bytes};

/// Filters for the stress test with DSP. `#[derive(clap::Args)]` turns the
/// fields into command-line options (`--high-pass 0.5`, `--car`, …).
#[derive(clap::Args, Debug)]
pub struct FilterArgs {
    /// High-pass (4th-order Butterworth) at this frequency, in Hz.
    #[arg(long)]
    high_pass: Option<f64>,
    /// Low-pass (4th-order Butterworth) at this frequency, in Hz.
    #[arg(long)]
    low_pass: Option<f64>,
    /// Mains notch at this frequency (50 or 60), all harmonics.
    #[arg(long)]
    notch: Option<f64>,
    /// Common average reference.
    #[arg(long)]
    car: bool,
    /// Start unfiltered and change to the filters after this many seconds,
    /// re-filtering the history (to measure the re-filter).
    #[arg(long)]
    refilter_after: Option<f64>,
    /// Also compute spectra, as PSD and TFR tiles would (to measure their
    /// cost): per stream a PSD of the first N channels (1 s segments,
    /// 2 s average, up to 500 Hz) and a TFR of channel 0 (up to 200 Hz,
    /// 0.5 s window, 25 ms steps).
    #[arg(long, value_name = "N")]
    spectra: Option<usize>,
}

impl FilterArgs {
    fn spec(&self) -> FilterSpec {
        FilterSpec {
            car: self.car,
            car_exclude: Vec::new(),
            high_pass_hz: self.high_pass,
            low_pass_hz: self.low_pass,
            notch: self.notch.map(Notch::new),
        }
    }
}

pub fn run(
    lsl: &Lsl,
    wait: f64,
    seconds: Option<f64>,
    history_s: f64,
    raw_history_s: f64,
    filters: &FilterArgs,
) -> Result<()> {
    let spec = filters.spec();
    // With --refilter-after the filters come later, as a change.
    let initial = if filters.refilter_after.is_some() {
        FilterSpec::default()
    } else {
        spec.clone()
    };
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
                &initial,
            )?);
        } else {
            log::info!(
                "skipping {} ({:?}, irregular rate): markers are shown in the window, not here",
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
    let change = filters.refilter_after.map(|after| (after, spec));
    // Optional spectra: one PSD and one TFR job per stream.
    let spectral = filters.spectra.map(|_| Spectral::start()).transpose()?;
    let mut jobs = Vec::new();
    if let (Some(sp), Some(n)) = (&spectral, filters.spectra) {
        for s in &streams {
            let psd = Kind::Psd {
                channels: (0..n.min(s.meta.channels)).collect(),
                segment_s: 1.0,
                average_s: 2.0,
                f_max: 500.0,
            };
            let tfr = Kind::Tfr {
                channel: 0,
                f_max: 200.0_f64.min(0.45 * s.meta.rate),
                window_s: 0.5,
                hop_s: 0.025,
                average_s: 0.0,
            };
            for kind in [psd, tfr] {
                let request = Request {
                    kind,
                    plane: lslviz_core::Plane::Filtered,
                };
                jobs.extend(sp.submit(&request, &s.store, &s.time, &s.stats));
            }
        }
        println!("spectra: {} jobs on the spectral thread", jobs.len());
    }
    print_loop(&streams, seconds, change, &jobs);
    drop(jobs);
    drop(spectral);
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

/// `change`: after this many seconds, switch to these filters.
/// `jobs`: spectral jobs, kept running and counted.
fn print_loop(
    streams: &[Subscription],
    seconds: Option<f64>,
    mut change: Option<(f64, FilterSpec)>,
    jobs: &[Handle],
) {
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
        if let Some((after, spec)) = &change
            && start.elapsed().as_secs_f64() >= *after
        {
            for s in streams {
                match s.set_filters(spec) {
                    Ok(true) => {}
                    Ok(false) => log::warn!("{}: filter queue full", s.meta.name),
                    Err(e) => log::warn!("{}: {e}", s.meta.name),
                }
            }
            println!("\nfilters changed: re-filtering the history");
            change = None;
        }
        let dt = prev_t.elapsed().as_secs_f64();
        prev_t = Instant::now();
        println!(
            "\n{:<24} {:>5} {:>9} {:>10} {:>12} {:>8} {:>6} {:>11} {:>10} {:>16}",
            "stream",
            "ch",
            "rate Hz",
            "recv/s",
            "received",
            "missing",
            "back",
            "latency ms",
            "offset µs",
            "50 Hz raw→filt"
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
            } else if m.stats.refiltering.load(Ordering::Relaxed) {
                "  re-filtering"
            } else {
                ""
            };
            println!(
                "{:<24} {:>5} {:>9.1} {:>10.0} {:>12} {:>8} {:>6} {:>11.1} {:>10.1} {:>16}{lost}",
                m.meta.name,
                m.meta.channels,
                m.meta.rate,
                (n - prev_n) as f64 / dt,
                n,
                missing,
                back,
                m.stats.latency() * 1e3,
                m.stats.offset() * 1e6,
                mains_text(m),
            );
            *p = [n, missing, back];
        }
        if !jobs.is_empty() {
            // Keep the jobs running (as a drawn tile would) and count what
            // arrived: PSD updates and TFR columns.
            let (mut updates, mut columns) = (0, 0);
            for h in jobs {
                h.touch();
                h.drain(|f| {
                    if f.times.is_empty() {
                        updates += 1;
                    } else {
                        columns += f.times.len();
                    }
                });
            }
            println!("spectra: {updates} PSD updates, {columns} TFR columns in the last second");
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

/// Amplitude of 50 Hz in the last second of channel 0, raw → filtered: a
/// check that the notch (and the rest of the filter path) is at work.
fn mains_text(m: &Subscription) -> String {
    let rate = m.meta.rate;
    let n = rate.round() as usize;
    // The last second of channel `ch` of a plane, if there is one.
    let read = |plane, ch: usize, v: &mut Vec<f32>| {
        let r = m.store.plane(plane);
        let end = r.written();
        v.resize(n, 0.0);
        end >= n as u64 && r.read(ch, end - n as u64, v)
    };
    // The channel with the strongest mains in the raw plane (the one a
    // notch has to work on), then the same channel filtered.
    let mut v = Vec::new();
    let mut raw: Option<(usize, f64)> = None;
    for ch in 0..m.meta.channels {
        if read(lslviz_core::Plane::Raw, ch, &mut v) {
            let a = amplitude(&v, 50.0, rate);
            if raw.is_none_or(|(_, best)| a > best) {
                raw = Some((ch, a));
            }
        }
    }
    let Some((ch, raw)) = raw else {
        return "–".into();
    };
    if !read(lslviz_core::Plane::Filtered, ch, &mut v) {
        return "–".into();
    }
    let filt = amplitude(&v, 50.0, rate);
    if m.store.has_raw() {
        format!("{raw:.2} → {filt:.2} (ch {ch})")
    } else {
        format!("{filt:.2} (ch {ch})")
    }
}

/// Amplitude of the frequency `f` in `x`: one DFT bin with a Hann window,
/// so slow drift and offsets don't leak into it (a plain rectangular
/// window let a drifting channel read as "50 Hz").
fn amplitude(x: &[f32], f: f64, rate: f64) -> f64 {
    let w = std::f64::consts::TAU * f / rate;
    let n = x.len() as f64;
    let (mut re, mut im, mut sum) = (0.0, 0.0, 0.0);
    for (k, &v) in x.iter().enumerate() {
        let hann = 0.5 - 0.5 * (std::f64::consts::TAU * k as f64 / n).cos();
        re += hann * f64::from(v) * (w * k as f64).cos();
        im -= hann * f64::from(v) * (w * k as f64).sin();
        sum += hann;
    }
    2.0 * re.hypot(im) / sum
}

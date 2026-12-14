//! `synth-outlet`: publishes synthetic LSL streams for stress tests and demos.
//!
//! ```text
//! cargo run --release -p synth-outlet                      # main stress set
//! cargo run --release -p synth-outlet -- --preset secondary
//! cargo run --release -p synth-outlet -- --preset custom --channels 32 --rate 500
//! ```
//!
//! Presets (AGENTS.md, "Stress tests"):
//! - `main`: 100 ch @ 22 kHz + 64 ch @ 1 kHz + a marker stream
//! - `secondary`: 256 ch @ 2 kHz (stresses per-channel overhead)
//!
//! Every regular stream carries a bump at each half second, and the marker
//! stream fires `"stim"` at exactly those times. All streams share one start
//! time, so a viewer that aligns streams correctly shows bumps and markers on
//! one vertical line.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use lslviz_log::{LogArgs, critical};
use lslviz_lsl::{ChannelFormat, Lsl, Outlet, StreamInfo};

/// Command-line options. `#[derive(Parser)]` makes clap generate the parser
/// and `--help` text from this struct and its doc comments (Python analogy:
/// `argparse`, declared as a dataclass).
#[derive(Parser)]
#[command(version, about = "Synthetic LSL streams for stress tests")]
struct Args {
    /// Which set of streams to publish.
    #[arg(long, value_enum, default_value_t = Preset::Main)]
    preset: Preset,
    /// Channels of the `custom` stream.
    #[arg(long, default_value_t = 100)]
    channels: usize,
    /// Sample rate of the `custom` stream in Hz (whole numbers).
    #[arg(long, default_value_t = 22_000)]
    rate: u32,
    /// Chunk duration in milliseconds (LabRecorder-like sources use 10–50).
    #[arg(long, default_value_t = 10.0)]
    chunk_ms: f64,
    /// Stop after this many seconds (default: run until Ctrl+C).
    #[arg(long)]
    seconds: Option<f64>,
    /// Path to the liblsl library (default: next to this program, then the system).
    #[arg(long)]
    liblsl: Option<PathBuf>,
    /// --log-level, --log-tcp, --log-tcp-level (shared by all our binaries).
    #[command(flatten)]
    log: LogArgs,
}

#[derive(Clone, Copy, ValueEnum)]
enum Preset {
    /// 100 ch @ 22 kHz + 64 ch @ 1 kHz + markers.
    Main,
    /// 256 ch @ 2 kHz.
    Secondary,
    /// One stream with --channels and --rate.
    Custom,
}

/// One regular stream to publish.
struct Spec {
    name: &'static str,
    stream_type: &'static str,
    channels: usize,
    rate: u32,
}

fn main() -> ExitCode {
    let args = Args::parse();
    // Keep the guard until `main` returns: dropping it flushes TCP logging.
    let _log = args.log.init();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            critical!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<()> {
    let lsl = Lsl::load(args.liblsl.as_deref())?;
    println!(
        "liblsl {}.{} from {}",
        lsl.library_version() / 100,
        lsl.library_version() % 100,
        lsl.path().display()
    );

    let (streams, markers) = match args.preset {
        Preset::Main => (
            vec![
                Spec {
                    name: "synth-ECoG",
                    stream_type: "EEG",
                    channels: 100,
                    rate: 22_000,
                },
                Spec {
                    name: "synth-EEG",
                    stream_type: "EEG",
                    channels: 64,
                    rate: 1_000,
                },
            ],
            true,
        ),
        Preset::Secondary => (
            vec![Spec {
                name: "synth-HD",
                stream_type: "EEG",
                channels: 256,
                rate: 2_000,
            }],
            false,
        ),
        Preset::Custom => (
            vec![Spec {
                name: "synth-custom",
                stream_type: "EEG",
                channels: args.channels,
                rate: args.rate,
            }],
            false,
        ),
    };

    // One shared start time: all streams count their samples from here, so
    // they stay aligned with each other and with the markers.
    let t0 = lsl.local_clock();
    let stop = AtomicBool::new(false);
    let sent: Vec<AtomicU64> = streams.iter().map(|_| AtomicU64::new(0)).collect();

    // `thread::scope`: threads that may borrow local variables (`lsl`,
    // `stop`, `sent`) because the scope waits for all of them before it ends.
    // Python analogy: a `with ThreadPoolExecutor()` block.
    std::thread::scope(|s| -> Result<()> {
        let mut handles = Vec::new();
        for (spec, counter) in streams.iter().zip(&sent) {
            let (lsl, stop) = (&lsl, &stop);
            let thread = std::thread::Builder::new().name(format!("outlet {}", spec.name));
            handles.push(thread.spawn_scoped(s, move || {
                run_stream(lsl, spec, args.chunk_ms, t0, stop, counter)
            })?);
        }
        if markers {
            let (lsl, stop) = (&lsl, &stop);
            let thread = std::thread::Builder::new().name("outlet synth-Markers".into());
            handles.push(thread.spawn_scoped(s, move || run_markers(lsl, t0, stop))?);
        }

        // Status line every 5 s, until --seconds is over (or Ctrl+C).
        let start = std::time::Instant::now();
        let mut next_report = 5.0;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let elapsed = start.elapsed().as_secs_f64();
            if handles.iter().any(|h| h.is_finished()) {
                break; // a stream thread failed; its error is reported below
            }
            if elapsed >= next_report {
                let parts: Vec<String> = streams
                    .iter()
                    .zip(&sent)
                    .map(|(sp, c)| {
                        format!(
                            "{} {:.1} s",
                            sp.name,
                            c.load(Ordering::Relaxed) as f64 / f64::from(sp.rate)
                        )
                    })
                    .collect();
                println!("[{elapsed:6.1} s] sent: {}", parts.join(", "));
                next_report += 5.0;
            }
            if args.seconds.is_some_and(|limit| elapsed >= limit) {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            h.join().expect("stream thread panicked")?;
        }
        Ok(())
    })
}

/// Publishes one regular stream with deadline pacing until `stop` is set.
fn run_stream(
    lsl: &Lsl,
    spec: &Spec,
    chunk_ms: f64,
    t0: f64,
    stop: &AtomicBool,
    sent_out: &AtomicU64,
) -> Result<()> {
    let c = spec.channels;
    let rate = f64::from(spec.rate);
    let mut info = StreamInfo::new(
        lsl,
        spec.name,
        spec.stream_type,
        c,
        rate,
        ChannelFormat::Float32,
        &format!("lslviz-synth-{}", spec.name),
    )?;
    let labels: Vec<String> = (1..=c).map(|i| format!("Ch{i:03}")).collect();
    info.set_channel_labels(&labels)?;
    let outlet =
        Outlet::new(&info, 0, 10).with_context(|| format!("creating outlet {}", spec.name))?;
    println!(
        "  {}: {} ch @ {} Hz, {} ms chunks",
        spec.name, c, spec.rate, chunk_ms
    );

    let table = one_second_of_signal(c, spec.rate as usize);
    let period = spec.rate as u64; // samples in the table
    let chunk = ((rate * chunk_ms / 1000.0).round() as u64).max(1);
    let mut buf = vec![0.0f32; chunk as usize * c];
    let mut sent: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        // Deadline pacing: send every whole chunk that is due by now,
        // according to the LSL clock. Oversleeping (Windows' ~15.6 ms timer)
        // just means two chunks go out together; nothing drifts.
        let due = ((lsl.local_clock() - t0) * rate) as u64;
        while due >= sent + chunk {
            for (k, row) in buf.chunks_exact_mut(c).enumerate() {
                let s = ((sent + k as u64) % period) as usize;
                row.copy_from_slice(&table[s * c..(s + 1) * c]);
            }
            // Timestamp of the *last* sample of the chunk (liblsl's convention).
            outlet.push_chunk_f32(&buf, t0 + (sent + chunk - 1) as f64 / rate)?;
            sent += chunk;
        }
        sent_out.store(sent, Ordering::Relaxed);
        let next_deadline = t0 + (sent + chunk) as f64 / rate;
        let wait = next_deadline - lsl.local_clock();
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
    }
    Ok(())
}

/// Publishes `"stim"` markers at t0 + k + 0.5 s, the times of the bumps.
fn run_markers(lsl: &Lsl, t0: f64, stop: &AtomicBool) -> Result<()> {
    let info = StreamInfo::new(
        lsl,
        "synth-Markers",
        "Markers",
        1,
        0.0,
        ChannelFormat::String,
        "lslviz-synth-markers",
    )?;
    let outlet = Outlet::new(&info, 0, 10).context("creating marker outlet")?;
    println!("  synth-Markers: \"stim\" every second, aligned with the bumps");
    let mut k = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let t = t0 + k as f64 + 0.5;
        let wait = t - lsl.local_clock();
        if wait > 0.0 {
            // Sleep in short steps so --seconds / stop is honoured promptly.
            std::thread::sleep(Duration::from_secs_f64(wait.min(0.2)));
            continue;
        }
        outlet.push_strings(&["stim"], t)?;
        k += 1;
    }
    Ok(())
}

/// One second of interleaved test signal in µV, periodic so it can loop:
/// a sine of 5–24 Hz (different per channel), 50 Hz mains plus its third
/// harmonic (for the notch), a DC offset of 0–90 µV per channel (for the
/// high-pass), noise, and a bump at 0.5 s (aligned with the markers). The
/// mains and the bump are the same on every channel, so CAR removes them.
fn one_second_of_signal(channels: usize, rate: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(channels * rate);
    let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
    let tau = std::f64::consts::TAU;
    for s in 0..rate {
        let t = s as f64 / rate as f64;
        let bump = 40.0 * (-((t - 0.5) / 0.01).powi(2)).exp();
        for c in 0..channels {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let noise = ((rng >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 10.0;
            let f = 5.0 + (c % 20) as f64;
            let mains = 5.0 * (tau * 50.0 * t).sin() + 2.0 * (tau * 150.0 * t).sin();
            let offset = 30.0 * (c % 4) as f64;
            let v = offset + 20.0 * (tau * f * t).sin() + mains + noise + bump;
            out.push(v as f32);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_is_periodic_and_has_the_bump_at_half_a_second() {
        let (c, rate) = (3, 1000);
        let sig = one_second_of_signal(c, rate);
        assert_eq!(sig.len(), c * rate);
        // Bump: channel 0 is much larger at 0.5 s than its neighbourhood mean.
        let at = |s: usize| sig[s * c];
        assert!(at(500) > 30.0, "{}", at(500));
        // Periodic: integer frequencies → the end joins the start smoothly.
        let jump = (at(rate - 1) - at(0)).abs();
        assert!(jump < 15.0, "discontinuity at the loop point: {jump}");
    }

    #[test]
    fn presets_parse() {
        let a = Args::try_parse_from([
            "synth-outlet",
            "--preset",
            "custom",
            "--channels",
            "8",
            "--rate",
            "500",
        ])
        .expect("valid arguments");
        assert!(matches!(a.preset, Preset::Custom));
        assert_eq!((a.channels, a.rate), (8, 500));
        assert!(Args::try_parse_from(["synth-outlet", "--preset", "nope"]).is_err());
    }
}

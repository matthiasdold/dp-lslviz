//! The dp-lslviz desktop application, as a library with two thin binaries:
//!
//! - `dp-lslviz` (`src/main.rs`): on Windows a GUI program, so no console
//!   window opens next to the app;
//! - `dp-lslviz-cli` (`src/bin/dp-lslviz-cli.rs`): the same program as a
//!   console program, for the terminal commands, `--help` and log output on
//!   Windows. (On Linux and macOS `dp-lslviz` is a console program anyway.)
//!
//! Both call [`main`]. This crate only wires the library crates together: it
//! starts threads, owns the egui/eframe window and routes commands between
//! them. Logic that can be tested without a window belongs in a library crate.
//!
//! Without a subcommand it opens the window. Two terminal commands:
//! ```text
//! dp-lslviz list       show the LSL streams on the network
//! dp-lslviz monitor    subscribe to them; print rate, missing samples, latency,
//!                      and this process's CPU and memory once per second
//! ```

mod discovery;
mod gui;
mod ingest;
mod markers;
mod monitor;
mod spectral;
mod telemetry;

// Tests check that hot paths don't allocate (AGENTS.md).
#[cfg(test)]
#[global_allocator]
static ALLOC: lslviz_testutil::CountingAlloc = lslviz_testutil::CountingAlloc;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use lslviz_log::{LogArgs, critical};
use lslviz_lsl::{Lsl, resolve_all};

#[derive(Parser)]
#[command(
    name = "dp-lslviz",
    version,
    about = "Visualizer for live LSL streams and XDF files"
)]
struct Cli {
    /// Path to the liblsl library (default: next to this program, then the system).
    #[arg(long, global = true)]
    liblsl: Option<PathBuf>,
    /// Seconds of raw (unfiltered) history kept per stream, besides the
    /// filtered history. 0 = none: saves half the memory, but filter changes
    /// then apply to new data only. Default: as long as the filtered history.
    #[arg(long, global = true, value_name = "SECONDS")]
    raw_history: Option<f64>,
    /// Workspace file to open (default: the default workspace from
    /// settings.yaml, else an empty canvas).
    #[arg(long, value_name = "FILE")]
    workspace: Option<PathBuf>,
    /// --log-level, --log-tcp, --log-tcp-level (shared by all our binaries).
    #[command(flatten)]
    log: LogArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

/// `#[derive(Subcommand)]` on an enum: each variant is a subcommand, its
/// fields are that subcommand's options (like `git commit -m`).
#[derive(Subcommand)]
enum Command {
    /// List the LSL streams on the network.
    List {
        /// Seconds to wait for streams to answer.
        #[arg(long, default_value_t = 1.0)]
        wait: f64,
    },
    /// Subscribe to all numeric streams and print live statistics.
    Monitor {
        /// Seconds to wait for streams to answer.
        #[arg(long, default_value_t = 1.0)]
        wait: f64,
        /// Stop after this many seconds (default: until Ctrl+C).
        #[arg(long)]
        seconds: Option<f64>,
        /// Seconds of history kept per stream (as the viewer will).
        #[arg(long, default_value_t = 20.0)]
        history: f64,
        #[command(flatten)]
        filters: monitor::FilterArgs,
    },
}

/// The whole program: parses the command line, then opens the window or
/// runs a terminal command.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    // Keep the guard until `main` returns: dropping it flushes TCP logging.
    let _log = cli.log.init();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // `{e:#}` prints the whole chain on one line: "context: cause".
            critical!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let load = || Lsl::load(cli.liblsl.as_deref());
    match cli.command {
        // No subcommand: the window. A missing liblsl is shown inside it.
        None => {
            let raw = raw_history(cli.raw_history, gui::HISTORY_S)?;
            gui::run(
                load().map_err(|e| {
                    log::error!("{e}");
                    e.to_string()
                }),
                raw,
                cli.workspace,
            )
        }
        Some(Command::List { wait }) => list(&load()?, wait),
        Some(Command::Monitor {
            wait,
            seconds,
            history,
            filters,
        }) => {
            let raw = raw_history(cli.raw_history, history)?;
            monitor::run(&load()?, wait, seconds, history, raw, &filters)
        }
    }
}

/// The raw history in seconds: `--raw-history`, or the whole `history`.
fn raw_history(arg: Option<f64>, history: f64) -> Result<f64> {
    let raw = arg.unwrap_or(history);
    // `contains` on a range: `0.0 <= raw && raw <= history` (false for NaN).
    anyhow::ensure!(
        (0.0..=history).contains(&raw),
        "--raw-history must be between 0 and {history} s (the filtered history), not {raw}"
    );
    Ok(raw)
}

fn list(lsl: &Lsl, wait: f64) -> Result<()> {
    let mut streams = resolve_all(lsl, wait)?;
    streams.sort_by_key(|s| (s.hostname(), s.name()));
    if streams.is_empty() {
        println!("No LSL streams found (waited {wait} s).");
        return Ok(());
    }
    println!(
        "{:<28} {:<10} {:>5} {:>10} {:<9} {:<20} source_id",
        "name", "type", "ch", "rate Hz", "format", "host"
    );
    for s in &streams {
        let rate = if s.nominal_srate() > 0.0 {
            format!("{:.1}", s.nominal_srate())
        } else {
            "irregular".to_string()
        };
        println!(
            "{:<28} {:<10} {:>5} {:>10} {:<9} {:<20} {}",
            s.name(),
            s.stream_type(),
            s.channel_count(),
            rate,
            format!("{:?}", s.channel_format()).to_lowercase(),
            s.hostname(),
            s.source_id()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::raw_history;

    #[test]
    fn raw_history_defaults_to_the_whole_history_and_is_bounded() {
        assert_eq!(raw_history(None, 20.0).unwrap(), 20.0);
        assert_eq!(raw_history(Some(0.0), 20.0).unwrap(), 0.0);
        assert_eq!(raw_history(Some(5.0), 20.0).unwrap(), 5.0);
        assert!(raw_history(Some(21.0), 20.0).is_err());
        assert!(raw_history(Some(-1.0), 20.0).is_err());
        assert!(raw_history(Some(f64::NAN), 20.0).is_err());
    }
}

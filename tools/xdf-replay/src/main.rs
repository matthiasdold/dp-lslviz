//! Republishes the streams of an XDF file as LSL outlets, paced like the
//! recording (or faster/slower), without a window. The viewer's Playback tab
//! does the same through `lslviz-replay`.
//!
//! `cargo run --release -p xdf-replay -- recording.xdf --speed 2 --loop`

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Parser;
use lslviz_log::{LogArgs, critical};
use lslviz_lsl::Lsl;
use lslviz_replay::{Event, Options, Player, State};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// The XDF file to republish.
    file: PathBuf,
    /// Playback speed (0.05–16).
    #[arg(long, default_value_t = 1.0)]
    speed: f64,
    /// Start over at the end, until Ctrl+C.
    #[arg(long = "loop")]
    looping: bool,
    /// Republish only these XDF stream ids (default: all).
    #[arg(long, value_delimiter = ',')]
    streams: Option<Vec<u32>>,
    /// Don't publish the "dp-lslviz playback" event stream.
    #[arg(long)]
    no_events: bool,
    /// Wait this many seconds before playing, so viewers can subscribe
    /// first (the start of the file is not sent twice).
    #[arg(long, default_value_t = 2.0)]
    wait: f64,
    /// Path to the liblsl library (default: next to this program, then the system).
    #[arg(long)]
    liblsl: Option<PathBuf>,
    /// --log-level, --log-tcp, --log-tcp-level (shared by all our binaries).
    #[command(flatten)]
    log: LogArgs,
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
    let options = Options {
        speed: args.speed,
        looping: args.looping,
        events: !args.no_events,
        ..Options::default()
    };
    let player = Player::start(&lsl, &args.file, options)?;
    // Indexing happens on the player thread; wait for its answer.
    let info = loop {
        match player.poll_event() {
            Some(Event::Opened(info)) => break info,
            Some(Event::Failed(e)) => bail!("cannot open {}: {e}", args.file.display()),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    println!("{}: {:.1} s", info.path.display(), info.duration);
    let mut selected = Vec::new();
    for (i, s) in info.streams.iter().enumerate() {
        let chosen = args.streams.as_ref().is_none_or(|ids| ids.contains(&s.id));
        if chosen {
            selected.push(i);
        }
        println!(
            "  [{}] {:<24} {:<8} {:>4} ch @ {:>8} Hz {:<8} {}",
            s.id,
            s.name,
            s.stream_type,
            s.channel_count,
            s.nominal_srate,
            s.format,
            if chosen {
                s.source_id.as_str()
            } else {
                "(not republished)"
            }
        );
    }
    if selected.len() != info.streams.len() {
        player.send(lslviz_replay::Command::Select(selected));
    }
    std::thread::sleep(Duration::from_secs_f64(args.wait.max(0.0)));
    player.send(lslviz_replay::Command::Play);
    println!(
        "playing at {}×{}",
        args.speed,
        if args.looping { ", looping" } else { "" }
    );
    // A status line every second until the end (Ctrl+C ends a loop).
    let mut last = -1.0;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let st = player.status();
        let pos = st.position();
        if (pos - last).abs() >= 1.0 || st.state() == State::Ended {
            let (with, outlets) = st.consumers();
            println!(
                "{pos:>8.1} / {:.1} s   {with}/{outlets} outlets with consumers",
                info.duration
            );
            last = pos;
        }
        if st.state() == State::Ended {
            break;
        }
    }
    player.join();
    Ok(())
}

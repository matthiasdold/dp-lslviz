//! Logging backend for the dp-lslviz binaries.
//!
//! # How logging works in Rust (Python analogy)
//! The `log` crate is the *API*, like `logging.getLogger(__name__).info(...)`:
//! library crates call `log::debug!`, `log::info!`, `log::warn!`,
//! `log::error!` and never decide where messages go. Each message is
//! automatically tagged with its module path (`lslviz_lsl::library`), which
//! plays the role of the logger name. The *backend*, the equivalent of
//! `logging.basicConfig(...)` plus handlers, is installed once by the binary
//! with [`init`]. With no backend, the macros do nothing.
//!
//! A disabled level costs one atomic load and a comparison: the macros check
//! `log::max_level()` before they even format the message.
//!
//! # Levels
//! Python's five levels, with Python's numbers:
//!
//! | Python | Rust call | number |
//! |---|---|---|
//! | `DEBUG` | `log::debug!` | 10 |
//! | `INFO` | `log::info!` | 20 |
//! | `WARNING` | `log::warn!` | 30 |
//! | `ERROR` | `log::error!` | 40 |
//! | `CRITICAL` | [`critical!`] (this crate) | 50 |
//!
//! `log` has no CRITICAL, so [`critical!`] goes straight to this backend.
//! It is for the binaries: "the program cannot continue". Libraries report
//! errors with `Result` and at most `log::error!`. (`log::trace!` exists too;
//! it maps to Python level 5, `TRACE`, and is below every level offered on
//! the command line, so it is never shown.)
//!
//! # Where records go
//! - **stderr**, always: `   12.345s WARNING  lslviz_app.monitor: message`.
//!   The time is seconds since start, the same style liblsl uses for its own
//!   stderr lines, so the two read well together.
//! - **A Python logging receiver over TCP**, with `--log-tcp`: exactly the
//!   format of `logging.handlers.SocketHandler` (see [`socket`]). The
//!   receiver shows real wall-clock times (`asctime`), computed from the
//!   record's `created` field.
//!
//! Logger names use dots, as in Python (`lslviz_app.monitor`), so a Python
//! receiver can filter them hierarchically (`getLogger("lslviz_app")`).
//!
//! # Rules (AGENTS.md)
//! Never log per chunk, per sample or per frame: only state changes (stream
//! lost, recovered, samples missing). Logging formats a `String`, which
//! allocates, so it is never part of a hot path's normal case.

mod pickle;
mod socket;

use std::fmt;
use std::io::Write;
use std::path::Path;
use std::str::FromStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pickle::Value;

/// Python's default port for `logging.handlers.SocketHandler`
/// (`logging.handlers.DEFAULT_TCP_LOGGING_PORT`).
pub const DEFAULT_TCP_PORT: u16 = 9020;

/// A Python logging level. The discriminants are Python's level numbers,
/// so `Level::Warning as i64 == 30`, and levels compare like numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug = 10,
    Info = 20,
    Warning = 30,
    Error = 40,
    Critical = 50,
}

impl Level {
    /// Python's level name, e.g. `"WARNING"`.
    pub fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
            Level::Critical => "CRITICAL",
        }
    }

    /// The most detailed `log` level that passes this threshold. For
    /// CRITICAL that is none: only [`critical!`] passes.
    fn filter(self) -> log::LevelFilter {
        match self {
            Level::Debug => log::LevelFilter::Debug,
            Level::Info => log::LevelFilter::Info,
            Level::Warning => log::LevelFilter::Warn,
            Level::Error => log::LevelFilter::Error,
            Level::Critical => log::LevelFilter::Off,
        }
    }
}

/// Logger names (Rust module paths) of our own code. Records from other
/// crates (wgpu, winit, eframe, …) pass only from WARNING up, whatever the
/// chosen level: their DEBUG and INFO output is very chatty, often per frame.
/// Python analogy: `logging.getLogger("wgpu").setLevel(logging.WARNING)`.
const OWN_CODE: [&str; 6] = [
    "lslviz",
    "dp_lslviz",
    "synth_outlet",
    "xdf_inspect",
    "ingest_bench",
    "fetch_liblsl",
];

fn is_own(target: &str) -> bool {
    OWN_CODE.iter().any(|p| target.starts_with(p))
}

/// Python's number and name for a `log` level.
fn python_level(level: log::Level) -> (i64, &'static str) {
    match level {
        log::Level::Error => (40, "ERROR"),
        log::Level::Warn => (30, "WARNING"),
        log::Level::Info => (20, "INFO"),
        log::Level::Debug => (10, "DEBUG"),
        log::Level::Trace => (5, "TRACE"),
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Parses level names as Python's `logging.setLevel` does: case-insensitive,
/// also `warn` and `fatal`, or the numbers 10…50.
impl FromStr for Level {
    type Err = String;
    fn from_str(s: &str) -> Result<Level, String> {
        Ok(match s.to_ascii_uppercase().as_str() {
            "DEBUG" | "10" => Level::Debug,
            "INFO" | "20" => Level::Info,
            "WARNING" | "WARN" | "30" => Level::Warning,
            "ERROR" | "40" => Level::Error,
            "CRITICAL" | "FATAL" | "50" => Level::Critical,
            _ => return Err("use debug, info, warning, error or critical".into()),
        })
    }
}

/// Logging options shared by every binary. Add them to a clap parser with
/// `#[command(flatten)] log: LogArgs` (clap copies these fields into the
/// parent's options, like `argparse`'s `parents=[...]`).
#[derive(clap::Args, Clone, Debug)]
pub struct LogArgs {
    /// Log level on stderr: debug, info, warning, error or critical.
    #[arg(long, value_name = "LEVEL", default_value = "warning", global = true)]
    pub log_level: Level,

    /// Also send log records to a Python logging receiver
    /// (`logging.handlers.SocketHandler` format). Without a value:
    /// `--log-tcp` = `--log-tcp=localhost:9020`.
    #[arg(
        long,
        value_name = "HOST:PORT",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "localhost:9020",
        global = true
    )]
    pub log_tcp: Option<String>,

    /// Log level for the TCP receiver (default: same as --log-level).
    #[arg(long, value_name = "LEVEL", global = true)]
    pub log_tcp_level: Option<Level>,
}

impl LogArgs {
    /// Installs the logger with these options; see [`init`].
    pub fn init(&self) -> LogGuard {
        init(&Config {
            level: self.log_level,
            tcp: self.log_tcp.clone(),
            tcp_level: self.log_tcp_level.unwrap_or(self.log_level),
        })
    }
}

/// Where log records go and from which level on.
#[derive(Clone, Debug)]
pub struct Config {
    /// Threshold for stderr.
    pub level: Level,
    /// `host:port` of a Python logging receiver, if any.
    pub tcp: Option<String>,
    /// Threshold for the receiver.
    pub tcp_level: Level,
}

/// Keeps the TCP sender running. When it is dropped (at the end of `main`)
/// it sends what is still queued and stops the sender thread. Python
/// analogy: `logging.shutdown()`, which Python runs at exit automatically;
/// Rust has no exit hooks, so hold the guard in `main`:
/// `let _log = args.log.init();` (a variable named `_` would drop it at once).
#[must_use = "dropping the guard stops TCP logging; keep it alive in `main`"]
pub struct LogGuard {
    thread: Option<JoinHandle<()>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        if let Some(logger) = LOGGER.get()
            && let Some(tcp) = &logger.tcp
        {
            tcp.sender.shutdown();
            let _ = thread.join();
            let dropped = tcp.dropped.load(Ordering::Relaxed);
            if dropped > 0 {
                internal_note(&format!(
                    "{dropped} log records were not sent to {} (queue full)",
                    tcp.addr
                ));
            }
        }
    }
}

/// The installed backend. `OnceLock`: set once, then read-only from every
/// thread (Python analogy: a module-level global assigned at startup).
static LOGGER: OnceLock<Logger> = OnceLock::new();

struct Logger {
    level: i64,
    tcp: Option<Tcp>,
    start: Instant,
    process: u32,
    process_name: String,
}

struct Tcp {
    addr: String,
    level: i64,
    sender: socket::Sender,
    dropped: AtomicU64,
}

/// Installs the logger. Call once, first thing in `main`, and keep the
/// returned guard until `main` ends. A second call changes nothing.
///
/// Also installs a panic hook, so a panic in any thread reaches the TCP
/// receiver as a CRITICAL record (stderr still gets Rust's usual message).
pub fn init(config: &Config) -> LogGuard {
    let mut thread = None;
    let tcp = config
        .tcp
        .as_ref()
        .and_then(|addr| match socket::start(addr.clone()) {
            Ok((sender, handle)) => {
                thread = Some(handle);
                Some(Tcp {
                    addr: addr.clone(),
                    level: config.tcp_level as i64,
                    sender,
                    dropped: AtomicU64::new(0),
                })
            }
            Err(e) => {
                internal_note(&format!("cannot start TCP logging: {e}"));
                None
            }
        });
    let process_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "MainProcess".into());
    let logger = Logger {
        level: config.level as i64,
        tcp,
        start: Instant::now(),
        process: std::process::id(),
        process_name,
    };
    let wanted = match &logger.tcp {
        Some(tcp) => config.level.min(config_level(tcp.level)),
        None => config.level,
    };
    if LOGGER.set(logger).is_err() {
        return LogGuard { thread: None }; // already installed
    }
    let installed = LOGGER.get().expect("set just above");
    // `set_logger` fails only if another backend was installed first.
    if log::set_logger(installed).is_ok() {
        log::set_max_level(wanted.filter());
    }
    install_panic_hook();
    LogGuard { thread }
}

fn config_level(n: i64) -> Level {
    match n {
        ..=10 => Level::Debug,
        11..=20 => Level::Info,
        21..=30 => Level::Warning,
        31..=40 => Level::Error,
        _ => Level::Critical,
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(logger) = LOGGER.get() {
            let loc = info.location();
            logger.emit(
                Record {
                    levelno: 50,
                    levelname: "CRITICAL",
                    target: "panic",
                    file: loc.map(|l| l.file()),
                    line: loc.map(|l| l.line()),
                },
                format_args!("{info}"),
                false, // stderr: Rust's default message below (with backtrace, if enabled)
            );
        }
        previous(info);
    }));
}

/// What a record says besides its message.
struct Record<'a> {
    levelno: i64,
    levelname: &'static str,
    target: &'a str,
    file: Option<&'a str>,
    line: Option<u32>,
}

impl Logger {
    fn emit(&self, rec: Record<'_>, args: fmt::Arguments<'_>, to_stderr: bool) {
        let stderr_wanted = to_stderr && rec.levelno >= self.level;
        let tcp = self.tcp.as_ref().filter(|t| rec.levelno >= t.level);
        if !stderr_wanted && tcp.is_none() {
            return;
        }
        let message = args.to_string();
        let name = rec.target.replace("::", ".");
        if stderr_wanted {
            let line = format!(
                "{:>9.3}s {:<8} {}: {}\n",
                self.start.elapsed().as_secs_f64(),
                rec.levelname,
                name,
                message
            );
            // One write of the whole line, so lines from several threads
            // never interleave.
            let _ = std::io::stderr().lock().write_all(line.as_bytes());
        }
        if let Some(tcp) = tcp {
            let frame = self.python_record(&rec, &name, &message);
            if !tcp.sender.try_send(frame) {
                tcp.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The `LogRecord.__dict__` that Python's SocketHandler would send,
    /// framed for the wire.
    fn python_record(&self, rec: &Record<'_>, name: &str, message: &str) -> Vec<u8> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let pathname = rec.file.unwrap_or("?");
        let path = Path::new(pathname);
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(pathname);
        let module = path.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
        let current = std::thread::current();
        let thread_name = current.name().unwrap_or("unnamed");
        let thread_no = THREAD_NO.with(|n| *n);
        let line = rec.line.map_or(Value::None, |l| Value::Int(i64::from(l)));
        socket::frame(|out| {
            pickle::write_dict(
                &[
                    ("name", Value::Str(name)),
                    ("msg", Value::Str(message)),
                    ("args", Value::None),
                    ("levelname", Value::Str(rec.levelname)),
                    ("levelno", Value::Int(rec.levelno)),
                    ("pathname", Value::Str(pathname)),
                    ("filename", Value::Str(filename)),
                    ("module", Value::Str(module)),
                    ("exc_info", Value::None),
                    ("exc_text", Value::None),
                    ("stack_info", Value::None),
                    ("lineno", line),
                    ("funcName", Value::None),
                    ("created", Value::Float(now.as_secs_f64())),
                    ("msecs", Value::Float(f64::from(now.subsec_millis()))),
                    (
                        "relativeCreated",
                        Value::Float(self.start.elapsed().as_secs_f64() * 1e3),
                    ),
                    ("thread", Value::Int(thread_no)),
                    ("threadName", Value::Str(thread_name)),
                    ("processName", Value::Str(&self.process_name)),
                    ("process", Value::Int(i64::from(self.process))),
                    ("taskName", Value::None),
                ],
                out,
            );
        })
    }
}

/// A small number per thread for the record's `thread` field (Rust has no
/// stable numeric thread id). Assigned on a thread's first log record.
static NEXT_THREAD_NO: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static THREAD_NO: i64 = NEXT_THREAD_NO.fetch_add(1, Ordering::Relaxed) as i64;
}

/// Connects the `log` macros to our logger.
impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        let (n, _) = python_level(metadata.level());
        (n >= 30 || is_own(metadata.target()))
            && (n >= self.level || self.tcp.as_ref().is_some_and(|t| n >= t.level))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return; // cheap: before any formatting
        }
        let (levelno, levelname) = python_level(record.level());
        self.emit(
            Record {
                levelno,
                levelname,
                target: record.target(),
                file: record.file(),
                line: record.line(),
            },
            *record.args(),
            true,
        );
    }

    fn flush(&self) {
        let _ = std::io::stderr().flush();
    }
}

/// Logs a CRITICAL record: Python's `logger.critical(...)`.
///
/// `macro_rules!` defines a macro: code that writes code at compile time.
/// `critical!("{n} streams", n = 3)` becomes a call to [`log_critical`] with
/// the caller's module, file and line filled in (as Python's logging finds
/// them by inspecting the call stack, but at zero runtime cost) and with
/// the message as `format_args!`, which formats lazily, without allocating
/// until the logger writes it.
#[macro_export]
macro_rules! critical {
    ($($arg:tt)+) => {
        $crate::log_critical(module_path!(), file!(), line!(), format_args!($($arg)+))
    };
}

/// The function behind [`critical!`]; call the macro instead.
#[doc(hidden)]
pub fn log_critical(target: &str, file: &str, line: u32, args: fmt::Arguments<'_>) {
    let record = Record {
        levelno: 50,
        levelname: "CRITICAL",
        target,
        file: Some(file),
        line: Some(line),
    };
    match LOGGER.get() {
        Some(logger) => logger.emit(record, args, true),
        None => eprintln!("CRITICAL {}: {args}", target.replace("::", ".")),
    }
}

/// A note about logging itself (receiver unreachable, records dropped).
/// Written straight to stderr: going through the logger could recurse.
fn internal_note(text: &str) {
    let t = LOGGER
        .get()
        .map_or(0.0, |l| l.start.elapsed().as_secs_f64());
    let line = format!("{t:>9.3}s WARNING  lslviz_log: {text}\n");
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        log: LogArgs,
        rest: Vec<String>,
    }

    #[test]
    fn levels_parse_like_python() {
        assert_eq!("debug".parse(), Ok(Level::Debug));
        assert_eq!("WARNING".parse(), Ok(Level::Warning));
        assert_eq!("warn".parse(), Ok(Level::Warning));
        assert_eq!("Fatal".parse(), Ok(Level::Critical));
        assert_eq!("40".parse(), Ok(Level::Error));
        assert!("verbose".parse::<Level>().is_err());
        assert!(Level::Debug < Level::Critical);
        assert_eq!(Level::Warning as i64, 30);
    }

    #[test]
    fn other_crates_only_from_warning_up() {
        assert!(is_own("lslviz_app::monitor") && is_own("dp_lslviz"));
        assert!(!is_own("wgpu_core::device") && !is_own("eframe"));
        let logger = Logger {
            level: 10,
            tcp: None,
            start: Instant::now(),
            process: 1,
            process_name: "x".into(),
        };
        let meta = |level, target| log::Metadata::builder().level(level).target(target).build();
        use log::Log;
        assert!(logger.enabled(&meta(log::Level::Debug, "lslviz_lsl::library")));
        assert!(!logger.enabled(&meta(log::Level::Info, "wgpu_hal::vulkan")));
        assert!(logger.enabled(&meta(log::Level::Warn, "wgpu_hal::vulkan")));
    }

    #[test]
    fn critical_threshold_silences_all_log_macros() {
        assert_eq!(Level::Critical.filter(), log::LevelFilter::Off);
        assert_eq!(Level::Warning.filter(), log::LevelFilter::Warn);
        assert_eq!(python_level(log::Level::Warn), (30, "WARNING"));
    }

    #[test]
    fn command_line_options() {
        let c = Cli::try_parse_from(["x"]).unwrap();
        assert_eq!(c.log.log_level, Level::Warning);
        assert_eq!(c.log.log_tcp, None);

        // A bare --log-tcp means Python's default port, and must not swallow
        // the next word (a subcommand or file name): hence `require_equals`.
        let c = Cli::try_parse_from(["x", "--log-tcp", "monitor"]).unwrap();
        assert_eq!(c.log.log_tcp.as_deref(), Some("localhost:9020"));
        assert_eq!(c.rest, ["monitor"]);

        let c = Cli::try_parse_from([
            "x",
            "--log-tcp=10.0.0.5:9999",
            "--log-level",
            "error",
            "--log-tcp-level=debug",
        ])
        .unwrap();
        assert_eq!(c.log.log_tcp.as_deref(), Some("10.0.0.5:9999"));
        assert_eq!(c.log.log_level, Level::Error);
        assert_eq!(c.log.log_tcp_level, Some(Level::Debug));
        assert!(Cli::try_parse_from(["x", "--log-level", "loud"]).is_err());
    }

    #[test]
    fn record_has_python_fields() {
        let logger = Logger {
            level: 30,
            tcp: None,
            start: Instant::now(),
            process: 4242,
            process_name: "dp-lslviz".into(),
        };
        let rec = Record {
            levelno: 30,
            levelname: "WARNING",
            target: "lslviz_app::monitor",
            file: Some("crates/lslviz-app/src/monitor.rs"),
            line: Some(77),
        };
        let f = logger.python_record(&rec, "lslviz_app.monitor", "3 samples missing");
        let n = u32::from_be_bytes([f[0], f[1], f[2], f[3]]) as usize;
        assert_eq!(n, f.len() - 4);
        let has = |s: &[u8]| f.windows(s.len()).any(|w| w == s);
        for key in [
            &b"levelno"[..],
            b"created",
            b"msecs",
            b"threadName",
            b"process",
        ] {
            assert!(has(key), "missing {}", String::from_utf8_lossy(key));
        }
        assert!(has(b"monitor.rs") && has(b"lslviz_app.monitor"));
    }

    /// Decodes a frame with real Python, the way a receiver does:
    /// `pickle.loads` + `logging.makeLogRecord` + a `Formatter`.
    /// Ignored by default because it needs `python3` on the PATH:
    /// `cargo test -p lslviz-log -- --ignored`
    #[test]
    #[ignore = "needs python3"]
    fn python_reads_our_records() {
        let logger = Logger {
            level: 30,
            tcp: None,
            start: Instant::now(),
            process: 4242,
            process_name: "dp-lslviz".into(),
        };
        let rec = Record {
            levelno: 50,
            levelname: "CRITICAL",
            target: "lslviz_app::monitor",
            file: Some("crates/lslviz-app/src/monitor.rs"),
            line: Some(77),
        };
        let frame = logger.python_record(&rec, "lslviz_app.monitor", "Grüße, 3 µs");
        let path = std::env::temp_dir().join(format!("lslviz-log-{}.bin", std::process::id()));
        std::fs::write(&path, &frame).unwrap();
        let script = r#"
import logging, pickle, struct, sys
data = open(sys.argv[1], "rb").read()
(n,) = struct.unpack(">L", data[:4])
assert n == len(data) - 4, (n, len(data))
rec = logging.makeLogRecord(pickle.loads(data[4:]))
fmt = logging.Formatter("%(levelname)s|%(levelno)d|%(name)s|%(module)s|%(filename)s:%(lineno)d|%(processName)s|%(process)d|%(message)s")
print(fmt.format(rec))
print(abs(rec.created - __import__("time").time()) < 60, type(rec.thread).__name__)
"#;
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", script])
            .arg(&path)
            .output()
            .expect("python3 not found");
        let _ = std::fs::remove_file(&path);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "CRITICAL|50|lslviz_app.monitor|monitor|monitor.rs:77|dp-lslviz|4242|Grüße, 3 µs\nTrue int\n"
        );
    }
}

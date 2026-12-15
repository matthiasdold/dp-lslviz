//! `dp-lslviz-cli`: dp-lslviz as a console program, for Windows.
//!
//! `dp-lslviz.exe` is a GUI program there and can't print to a terminal (see
//! `src/main.rs`). This twin can: `dp-lslviz-cli list`, `dp-lslviz-cli
//! monitor`, `--help`, and the GUI with its log on the terminal.
//!
//! On Linux and macOS `dp-lslviz` already does all of that, so this program
//! only points there. (It then doesn't link the whole app a second time,
//! which keeps builds fast and the binary tiny.)

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    lslviz_app::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "dp-lslviz-cli is the console twin of dp-lslviz on Windows; here, use `dp-lslviz` directly."
    );
    std::process::ExitCode::FAILURE
}

//! `dp-lslviz`: the desktop app (all code is in the `lslviz_app` library).
//!
//! On Windows this is a GUI program (`windows_subsystem = "windows"`): started
//! by a double-click, no console window opens next to it. The price: it has
//! no terminal output, so `--help`, `list`, `monitor` and logs to stderr show
//! nothing. Use `dp-lslviz-cli.exe` for those. On Linux and macOS the
//! attribute does nothing and this program works in a terminal as well.

// `cfg_attr(condition, attribute)`: apply the attribute only when the
// condition holds, here when compiling for Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    lslviz_app::main()
}

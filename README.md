# dp-lslviz

A fast, light viewer for live [Lab Streaming Layer (LSL)](https://labstreaminglayer.org) streams and XDF recordings, written in Rust. It runs on Windows, Linux and macOS.

![The dp-lslviz window: time series of live LSL streams, with PSD and time-frequency tiles](docs/assets/screenshot.png)

https://github.com/user-attachments/assets/f1c3b7e0-4b3a-4781-a1e7-ea69484f8296

- **Many channels at high rates:** built for 100 channels at 22 kHz plus slower streams at the same time, with no dropped samples.
- **Light footprint:** CPU, memory and GPU use are kept low, so it can run on the same PC as the amplifier software and LabRecorder. The status bar shows the viewer's own CPU and memory use. Background work (spectra, stream discovery) runs at lower priority.
- **Time series** with 20 s of history per stream, scroll or sweep, gain and stacking per tile, and markers drawn in every tile.
- **Filters:** common average reference, high-pass, low-pass and mains notch. Changing a filter re-filters the history, and every tile can show raw or filtered data.
- **Spectra:** PSD (Welch, several channels overlaid) and a time-frequency plot (STFT) on the shared time axis.
- **XDF playback:** XDF files are republished as LSL streams, at any speed.
- **Workspaces:** your layout, filters and tiles are saved automatically to a readable YAML file.

Recording and analysis are out of scope. Use [LabRecorder](https://github.com/labstreaminglayer/App-LabRecorder) to record.

Documentation: <https://matthiasdold.github.io/dp-lslviz/> (sources in [`docs/`](docs/), built with [Zensical](https://zensical.org))

## Install

Releases are not published yet. Until then, [build from source](#build-from-source).

### Windows

1. Download `dp-lslviz-<version>-windows-x86_64.zip` from the [releases](https://github.com/matthiasdold/dp-lslviz/releases) and unzip it anywhere. Admin rights aren't needed.
2. Start `dp-lslviz.exe`.
   - **SmartScreen** may show "Windows protected your PC" because the program isn't signed yet. Click *More info* → *Run anyway*.
   - The zip includes liblsl and the Microsoft Visual C++ runtime it needs. Keep the files together.
   - When you start an XDF playback, the Windows firewall may ask for network access. Allow it on private networks.
3. `dp-lslviz-cli.exe` is the same program for the terminal: `dp-lslviz-cli list`, `dp-lslviz-cli monitor`, `--help`. `xdf-replay.exe` republishes an XDF file without a window.

Or with [Scoop](https://scoop.sh), also without admin rights, with updates through `scoop update`:

```powershell
scoop bucket add dp-lslviz https://github.com/matthiasdold/dp-lslviz
scoop install dp-lslviz/dp-lslviz
```

### Linux and macOS

- **Linux:** `dp-lslviz-<version>-linux-x86_64.tar.gz`, for glibc 2.35+ (Ubuntu 22.04 and newer). Unpack it and start `./dp-lslviz`.
- **macOS:** `dp-lslviz-<version>-macos-universal.zip` holds `dp-lslviz.app` (Apple silicon and Intel, macOS 11+). It isn't notarized yet: on the first start, allow it under System Settings → Privacy & Security → *Open Anyway*.

## Use

```text
dp-lslviz                         open the window
dp-lslviz --workspace lab.workspace.yaml
dp-lslviz list                    list the LSL streams on the network
dp-lslviz monitor                 subscribe to all streams and print rates, missing samples,
                                  latency, and this program's CPU and memory, once per second
dp-lslviz --help                  all options
```

On Windows, use `dp-lslviz-cli` for the terminal commands.

## Build from source

You need a recent stable Rust toolchain ([rustup](https://rustup.rs)) and `curl` and `tar`, which ship with Windows 10+, macOS and Linux. No C/C++ toolchain or CMake is needed: liblsl is loaded at run time from the official prebuilt library.

```sh
git clone https://github.com/matthiasdold/dp-lslviz
cd dp-lslviz
cargo fetch-liblsl            # once per machine: downloads the pinned official liblsl,
                              # checks its SHA-256 and puts it next to the executables
cargo run --release           # opens the window
```

Test streams without an amplifier:

```sh
cargo run --release -p synth-outlet                  # 100 ch @ 22 kHz + 64 ch @ 1 kHz + markers
cargo run --release -p xdf-replay -- recording.xdf   # republish an XDF file headless
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). The rules for the code (performance, threading and footprint) are in [AGENTS.md](AGENTS.md).

## License

[MIT](LICENSE). The release archives also contain the official [liblsl](https://github.com/sccn/liblsl) library (MIT) and its license.

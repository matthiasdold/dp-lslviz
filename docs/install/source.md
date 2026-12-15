# Build from source

You need:

- a recent stable Rust toolchain ([rustup](https://rustup.rs));
- `curl` and `tar`, which ship with Windows 10+, macOS and Linux.

No C/C++ toolchain or CMake is needed: liblsl is loaded at run time from the official prebuilt library.

```sh
git clone https://github.com/matthiasdold/dp-lslviz
cd dp-lslviz
cargo fetch-liblsl     # once per machine: downloads the pinned official liblsl,
                       # checks its SHA-256 and puts it next to the executables
cargo run --release    # opens the window
```

On Windows, `cargo run --release --bin dp-lslviz-cli -- monitor` runs the terminal commands.

## Test streams without an amplifier

```sh
cargo run --release -p synth-outlet                    # 100 ch @ 22 kHz + 64 ch @ 1 kHz + markers
cargo run --release -p synth-outlet -- --preset secondary   # 256 ch @ 2 kHz
cargo run --release -p xdf-replay -- recording.xdf     # republish an XDF file without a window
```

## Where liblsl is looked for

1. the path given with `--liblsl`;
2. the `LSLVIZ_LIBLSL` environment variable;
3. next to the executable (macOS: also `../Frameworks`);
4. the system's library search path.

If none works, the app starts and says which places it tried and why each failed.

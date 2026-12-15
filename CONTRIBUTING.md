# Contributing to dp-lslviz

Thanks for your interest! Issues and pull requests are welcome.

## Before you start

- Read [AGENTS.md](AGENTS.md). It holds the rules this code follows:
  - performance targets and the footprint budget (kept light, so the viewer can run next to recording software);
  - threading: no async runtimes and no blocking locks on the hot paths;
  - no allocation in hot paths, backed by tests;
  - where `unsafe` is allowed, and the cross-platform rules.
- For larger changes, please open an issue first.

## Set up

```sh
cargo fetch-liblsl     # once per machine: the pinned official liblsl, SHA-256 checked
```

No C/C++ toolchain is needed. liblsl is loaded at run time (`libloading`).

## Check before every pull request

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Tests that need liblsl or a network are marked `#[ignore]`. Run them with:

```sh
cargo test -p lslviz-lsl -p lslviz-replay -- --ignored
```

## Performance changes

Never optimise without measuring.
1. Record a baseline with the relevant benchmark or stress test, in `--release`.
2. Make the change.
3. Report the numbers before and after.

The stress tests:

```sh
cargo run --release -p synth-outlet                      # main load: 100 ch @ 22 kHz + 64 ch @ 1 kHz + markers
cargo run --release -p synth-outlet -- --preset secondary
cargo run --release -- monitor --seconds 20              # rates, missing samples, CPU, memory
```

Every report includes CPU % and resident memory next to fps and dropped samples.

## Data files

Never commit `.xdf` or `.xdfz` files to `main`. `.gitignore` blocks them. Generate test data in code where possible. Small CI fixtures may only go on the `develop` branch.

## Windows

`dp-lslviz.exe` is a GUI program without a console window, so it prints nothing in a terminal. Use `dp-lslviz-cli.exe` (`cargo run --bin dp-lslviz-cli -- …`) to see `--help`, `list`, `monitor` and logs.

## Making a release

Releases are built by `.github/workflows/release.yml` when a version tag is pushed.

1. **Version and changelog.** Set `version` in `[workspace.package]` of `Cargo.toml`. In `CHANGELOG.md`, rename `## [Unreleased]` to `## [0.1.0] - YYYY-MM-DD` and start a new empty `## [Unreleased]` above it. Commit and push to `main`, and wait for CI to pass.
2. **Stress test** (main load, `--release`): note CPU %, memory, fps and dropped samples in the changelog.
3. **Tag:**
   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```
   The workflow checks that the tag matches `Cargo.toml` and that the changelog has the section, then builds Windows, Linux and macOS archives (about 15 minutes) into a **draft** release with `SHA256SUMS`.
4. **Smoke test the draft** on Windows, from the draft's `…-windows-x86_64.zip`, ideally on a clean PC without developer tools and as a standard user: start, a live stream, LabRecorder at the same time, an XDF playback, saving and opening a workspace.
5. **Publish** the draft on GitHub (Releases → the draft → Edit → Publish release). Publishing runs `.github/workflows/scoop.yml`, which commits the new Scoop manifest `bucket/dp-lslviz.json` to `main`.

**Test builds:** a tag with a suffix, such as `v0.1.0-rc.1`, builds the same archives as a draft **pre-release** without needing a changelog section, and doesn't touch the Scoop manifest. Delete the draft and the tag afterwards (`git push --delete origin v0.1.0-rc.1`, `git tag -d v0.1.0-rc.1`).

To build the archives locally: `cargo build --profile dist` (the release profile without debug information, stripped).

## License

By contributing you agree that your contributions are licensed under the [MIT License](LICENSE).

# Changelog

All notable changes to this project are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [0.1.0] - 2026-12-15

First public version, in preparation (0.1.0).

### Added
- Live LSL viewer: discovery, one ingest thread per stream, 20 s of raw and filtered history per stream.
- Time-series tiles drawn on the GPU (wgpu), with a CPU fallback. They have:
  - scroll and sweep, freeze and pan through the history;
  - gain and stacking per tile, channel selection linked across all tiles;
  - markers drawn in every tile.
- Filters: common average reference (with excluded channels), Butterworth high-pass and low-pass, and a mains notch (50/60 Hz with harmonics). Changing a filter re-filters the history.
- PSD tiles (Welch, several channels overlaid) and TFR tiles (STFT, optional averaging) with zoomable frequency axes.
- XDF playback: republishes XDF files as LSL streams (speed, loop, seek, stream selection), in the app and headless (`xdf-replay`).
- Workspace files (YAML): layout, tiles, filters, colours and display settings, saved automatically. `settings.yaml` keeps the default workspace, recent workspaces and the theme.
- Light and dark theme.
- The Dareplane logo as the program icon: window, Windows executables (with version information), macOS app, Linux archive, documentation site.
- Terminal commands `list` and `monitor`.
- Own CPU and memory use in the status bar and in `monitor`, on Windows, Linux and macOS. Background threads (spectra, discovery, file saving) run at lower priority.
- On Windows, `dp-lslviz.exe` is a GUI program (no console window) and `dp-lslviz-cli.exe` is its console twin.
- Release archives for Windows (zip, with liblsl and the Visual C++ runtime; no admin rights needed), Linux (tar.gz, glibc 2.35+) and macOS (universal `.app`), with `SHA256SUMS`; a Scoop bucket for Windows.

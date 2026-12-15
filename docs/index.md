# dp-lslviz

A fast, light viewer for live [Lab Streaming Layer (LSL)](https://labstreaminglayer.org) streams and XDF recordings, for Windows, Linux and macOS.

![The dp-lslviz window: time series of live LSL streams, with PSD and time-frequency tiles](assets/screenshot.png)

- **Many channels at high rates:** built for 100 channels at 22 kHz plus slower streams at the same time, without dropping samples.
- **Light footprint:** CPU, memory and GPU use are kept low, so it can run on the same PC as the amplifier software and [LabRecorder](https://github.com/labstreaminglayer/App-LabRecorder). It is designed to drop frames rather than samples, and to leave CPU time to the recorder. See [Footprint](footprint.md).
- **Time series** with 20 s of history per stream, scroll or sweep, freeze and pan, gain and stacking per tile, and markers in every tile.
- **Filters:** common average reference, high-pass, low-pass and mains notch. Changing a filter re-filters the history, and every tile can show raw or filtered data.
- **Spectra:** a PSD with several channels overlaid, and a time-frequency plot (TFR) on the shared time axis.
- **XDF playback:** recordings are republished as LSL streams, at any speed.
- **Workspaces:** your layout, tiles and filters are saved automatically to a readable YAML file.

Recording and analysis are out of scope: dp-lslviz only shows signals.

## Demo

<video controls muted playsinline preload="metadata" width="100%" poster="assets/screenshot.png">
  <source src="assets/example.mp4" type="video/mp4">
  Your browser can't play this video. <a href="assets/example.mp4">Download it</a> (MP4, 4.4 MB).
</video>

[Install on Windows](install/windows.md){ .md-button .md-button--primary } [Quick start](quickstart.md){ .md-button }

!!! note "Status"
    The first release (0.1.0) is in preparation. Until then, [build from source](install/source.md).

Source code and issues: [github.com/matthiasdold/dp-lslviz](https://github.com/matthiasdold/dp-lslviz) · License: MIT

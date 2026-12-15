# Contributing

Issues and pull requests are welcome on [GitHub](https://github.com/matthiasdold/dp-lslviz).

- [CONTRIBUTING.md](https://github.com/matthiasdold/dp-lslviz/blob/main/CONTRIBUTING.md): set up, the checks before a pull request, performance measurements, and the data rules.
- [AGENTS.md](https://github.com/matthiasdold/dp-lslviz/blob/main/AGENTS.md): the rules the code follows (performance, threading, footprint, cross-platform).
- [CHANGELOG.md](https://github.com/matthiasdold/dp-lslviz/blob/main/CHANGELOG.md): what changed in each version.

## Architecture in one picture

```mermaid
flowchart LR
  LSL((LSL inlet)) --> I[ingest thread<br/>per stream]
  XDF[(XDF file)] --> P[playback:<br/>republished as LSL] --> LSL
  I --> RAW[(raw history)]
  I --> F[CAR + filters] --> FILT[(filtered history)]
  RAW --> UI[tiles: time series<br/>drawn on the GPU]
  FILT --> UI
  RAW --> S[spectral thread:<br/>PSD, TFR]
  FILT --> S --> UI
```

- **No locks** between threads on the data path. Each history has one writer, and readers never block it.
- **No allocation** in the per-sample code, checked by tests.
- **Downsampling** for display uses min/max per pixel column, never every n-th sample.
- **liblsl** is loaded at run time from the official build. No C/C++ toolchain is needed.

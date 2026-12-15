# Footprint

dp-lslviz is kept light, so that it can run on the same PC as the amplifier driver and the recording software. If a viewer there starved them, data could be lost that can't be recorded again. So CPU time, memory, wake-ups and GPU time are budgets, just like frames per second. When they conflict, it is designed to drop frames rather than samples, and to leave CPU time to the recorder.

## Targets

At the main stress load (100 channels at 22 kHz plus 64 channels at 1 kHz plus a marker stream):

| Budget | Target |
|---|---|
| Ingest and filters | ≤ 10 % of one core for the 22 kHz stream |
| Whole program, with a GPU | ≤ 25 % of one core on average |
| Memory | ≤ 560 MB at the maximum settings; ≤ 350 MB with `--raw-history 0`; flat over hours |
| Frame rate | capped, 60 fps by default (30 fps when rendering in software) |

## What it does to stay light

- **Idle is close to zero CPU.** No busy waiting: threads block on the network or sleep until they have work.
- **It redraws only when something changed.** A minimized window, or the Playback tab, stops drawing and stops the spectra; ingest continues.
- **It never raises any thread's priority.** Background work (spectra, stream discovery, file saving) runs at **lower** priority, so it gives way to the recorder and to ingest: below normal on Windows, nice +10 on Linux, the "utility" class on macOS. The GPU is requested in low-power mode; set `WGPU_POWER_PREF=high` for the high-performance GPU.
- **No disk writes while live,** except settings, workspaces and logs you ask for.
- **The status bar** shows the program's own CPU % (of one core) and memory, next to fps and dropped samples. On Windows the memory is the working set, slightly more than Task Manager's "Memory" column.

## On a weak or busy PC

- `--raw-history 0` keeps no raw copy of the history: about half the memory. Filter changes then apply to new data only.
- Lower the frame-rate cap in the Display panel.
- Keep TFR tiles few and their steps coarse (50–100 ms).
- Close tiles you don't need: each tile costs drawing time, even though ingest is the same.

## Measure it yourself

```sh
dp-lslviz monitor --seconds 20
```

This subscribes to every stream without a window and prints rates, missing samples, latency, and its own CPU and memory once per second.

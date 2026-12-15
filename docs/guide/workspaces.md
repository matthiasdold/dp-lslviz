# Workspaces

A workspace is a YAML file (`*.workspace.yaml`) with everything you set up:

- the streams and how to find them again;
- hidden channels and filters;
- the tiles and their settings;
- the layout;
- the colours and display settings;
- the playback preferences.

## Saving

- **Workspace ▾ → Save as…** (Ctrl+Shift+S) once. After that, every change is saved **automatically**, 2 s after the last change. Ctrl+S saves at once.
- The tab bar shows the name and `✓ saved` or `● unsaved`.
- Files are written atomically (to a temporary file, then renamed), so a crash never leaves half a file.

## Opening

- **Workspace ▾ → Open…** (Ctrl+O) or **Recent**, or `dp-lslviz --workspace lab.workspace.yaml`.
- **Use as default workspace** opens it at every start without `--workspace`.
- Streams that the new workspace also uses stay connected and keep their history.
- A stream that isn't there yet shows "Waiting for …". It connects as soon as it appears.

## How streams are found again

By **name and type**, and also by **channel count** and **source id** when they are saved. Republished XDF streams are saved without their source id, so **one workspace works for live recording and for playback**. Channels are saved by **name**.

## Editing by hand

You can edit the file while dp-lslviz is closed. Every field may be left out, in which case it takes its default; unknown fields are ignored. Comments are not kept when the app saves.

```yaml
version: 1
display:
  window_s: 10.0
  mode: sweep               # scroll | sweep
  mains_hz: 50              # 50 | 60
streams:
  amp:
    match: { name: ECoG-Amp, type: EEG }
    hidden_channels: [Ch99, Ch100]
    filters:
      car: true
      car_exclude: [Ch17]
      high_pass_hz: 1.0     # null = off
      low_pass_hz: null
      notch: true
tiles:
  ts-amp:  { kind: timeseries, stream: amp, input: filtered }
  psd-1:   { kind: psd, stream: amp, channels: [Ch01, Ch05], freq_hz: [1.0, 200.0] }
  tfr-1:   { kind: tfr, stream: amp, channel: Ch05, window_s: 0.5, average_s: 0.25 }
layout:
- { width: 0.6, tiles: [ts-amp], heights: [1.0] }
- { width: 0.4, tiles: [psd-1, tfr-1], heights: [0.5, 0.5] }
```

A file written by a newer dp-lslviz, or one that can't be read, is reported and left untouched.

## Settings of this PC

`settings.yaml` holds the default workspace, the recent workspaces and the theme. It lives in the OS config folder:

- Windows: `%APPDATA%\dp-lslviz\`;
- Linux: `~/.config/dp-lslviz/`;
- macOS: `~/Library/Application Support/dp-lslviz/`.

Workspaces never contain these settings, so sharing a workspace never changes someone else's theme.

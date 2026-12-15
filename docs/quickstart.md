# Quick start

## See a live stream

1. Start the amplifier software (or `synth-outlet` for test streams) so that its LSL stream is on the network.
2. Start dp-lslviz. The busiest stream gets a tile by itself.
3. Add more streams with **Streams ▾** or **+ Tile ▾**.

LabRecorder can record at the same time: dp-lslviz is just one more LSL consumer.

## Find your way around

- **Window** and **Scroll / Sweep** in the quick bar set the visible time span (up to 20 s) and how new data enters.
- **Space** freezes the view. Ingest continues, and you can drag a tile to look back through the 20 s of history.
- **Ctrl + wheel** changes the time window, **Ctrl + wheel over the channel names** the gain, and **+ / −** the gain of the tile under the mouse.
- **Right-click a channel** for a PSD or TFR of it, to add it to a PSD, to hide it, or to exclude it from the common average.
- **Filters ▾** sets CAR, high-pass, low-pass and the notch per stream. **Mains 50 / 60** in the quick bar sets the notch frequency.

## Open an XDF file

Switch to the **Playback** tab (Ctrl+2). Click **Open XDF…** or drop the file onto the window, tick the streams, and press **Play**. The streams appear in the Viz tab like live ones. See [Playback](guide/playback.md).

## Keep your setup

**Workspace ▾ → Save as…** once. After that, every change is saved automatically. See [Workspaces](guide/workspaces.md).

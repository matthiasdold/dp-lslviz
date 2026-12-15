# XDF playback

The **Playback** tab (Ctrl+2) republishes the streams of an XDF file as LSL streams. dp-lslviz then shows them like live streams, and any other LSL program on the network can receive them too.

- **Open:** **Open XDF…**, type a path, or drop the file onto the window. Large files are indexed in the background first.
- **Streams:** tick the ones to republish. Select all and Deselect all are there for files with many streams.
- **Transport:**
  - play, pause and stop;
  - seek by clicking the bar, which shows the file's markers as ticks;
  - loop;
  - **speed**: any value above 0, up to 16×.
- **Timing:** the file's own timing is kept, jitter and gaps included. Streams recorded on different machines stay aligned through the file's clock offsets.
- **When paused,** the Viz tab keeps scrolling and shows a gap.
- A **mini transport** in the status bar works from both tabs.

**Auto-add tiles:** when playback starts, the republished streams get time-series tiles. If the canvas already shows one of the file's streams, for example from a workspace made for this recording, nothing is added. The other streams are then in **Streams ▾**.

**Playback events:** an extra marker stream announces play, pause, stop, seek, loop and speed changes, so they show up as markers.

!!! tip "High speeds cost CPU"
    The data rate grows with the speed: at 4×, a 100-channel 22 kHz stream is 8.8 million values per second. Keep the speed low on a PC that is also recording.

Without a window: `xdf-replay recording.xdf --speed 1 --loop`.

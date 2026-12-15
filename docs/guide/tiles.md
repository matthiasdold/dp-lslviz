# Tiles and layout

The canvas is a grid of columns, each holding tiles stacked vertically. Drag a tile's header to move it, and drag the borders between tiles to resize them.

## Kinds

| Tile | Shows |
|---|---|
| **Time series** | all channels of one stream, stacked |
| **PSD** | power spectral density of one or more channels of one stream, overlaid |
| **TFR** | time-frequency plot of one channel, on the same time axis as the time series |

Add tiles with **+ Tile ▾** (choose kind, stream, channels, raw or filtered input, and where to put the tile), or by right-clicking a channel in a time series.

## Time series

- **Offset** sets the spacing between channels. **Gain** scales the amplitude: `auto` fits it to the data, or use the slider or type a factor. They are independent, so traces may overlap, as in EEG viewers.
- **Wheel** scrolls through the channels when they don't all fit. **Shift + wheel** changes the spacing.
- **Click a channel name** to select it. It is then highlighted in every tile, also in PSD legends.
- **Input raw / filtered** per tile, in ≡. Raw needs raw history (see [Footprint](../footprint.md)).
- **Markers** from every marker stream are drawn as lines with labels in every tile. You can turn them off in the Display panel.

## Colours

**Colour ▾** in the quick bar: uniform (default), sequential along the channel order, categorical (8 colour-blind-safe colours), or by channel group from the stream's metadata. A tile can override it in ≡. The same channel has the same colour in every tile.

The theme follows the OS, or use the ◐ toggle in the tab bar (Ctrl+Shift+L).

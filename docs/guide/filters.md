# Filters

**Filters ▾** sets per stream:

| Filter | What it does |
|---|---|
| **CAR** | common average reference: subtracts the mean of all channels from each channel. Exclude bad channels from the average with a channel's right-click menu. |
| **High-pass** | 4th-order Butterworth |
| **Low-pass** | 4th-order Butterworth (with a high-pass: a band-pass) |
| **Notch** | the mains frequency (50 or 60 Hz, quick bar) and its harmonics |

## Changes apply to the whole history

dp-lslviz keeps two copies of each stream's history: **raw** (as received) and **filtered**. When you change a filter, the filtered history is recomputed from the raw one in the background, while new data keeps flowing. There is no seam at the moment of the change.

Filters are **causal** (forward only, as in a live recording system), also when the history is recomputed. The view therefore shows what an online system would see, including filter delays, never a zero-phase result.

With `--raw-history 0` there is no raw copy. This saves memory, but filter changes then apply to new data only (see [Footprint](../footprint.md)).

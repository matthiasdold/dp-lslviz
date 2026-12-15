# PSD and TFR

Both read a stream's raw or filtered history (the tile's **Input**). They are computed on their own background thread, which reads the history like any other reader: ingest never waits for it.

## Frequency axis

In both tiles:

- **Wheel** zooms the frequency range around the pointer, **drag** pans it, and **double-click** shows the whole range.
  - PSD: over the plot and its frequency axis.
  - TFR: over the frequency labels, or with the plain wheel over the image. There, **Ctrl + wheel** stays the time zoom.
- **Linear or logarithmic** frequency axis: in ≡.
- **Top of the range:** half the sample rate for the PSD, 200 Hz for the TFR. When the tile shows filtered data and the stream has a **low-pass**, the range ends at the low-pass cutoff: above it there is only the filter's roll-off.

Zooming only changes what is shown. Nothing is recomputed.

## PSD

Welch's method:

- Hann-windowed segments with 50 % overlap;
- mean removed;
- one-sided power spectral density in unit²/Hz, shown in dB;
- an exponential average over the **averaging** time (1–10 s).

The **segment** length is rounded to a power of two in samples. Bins are `rate / n` apart.

A new PSD starts from the recent history, so the first result is already averaged.

## TFR

A short-time Fourier transform (STFT) of one channel:

1. **Downsampling:** low-pass filtered, then downsampled so that at least 4 samples remain per period of the highest frequency shown. For example, 22 kHz becomes about 815 Hz.
2. **Window:** the number of samples is rounded to a power of two, so the real window length `T` can differ from the setting by up to ×1.4. The hover over the window setting shows the real length and the resolution.
3. **Every step:** the newest `T` of data, Hann window, FFT, power spectral density in dB. One column per step. Each column is placed at the **centre** of its window, so the newest column lies `T/2` behind the newest data.

**Resolution.** Frequency resolution is about `1.44 / T` (−3 dB width). Time resolution is about `T`, with half the power within `T/2`. A longer window sharpens frequency and blurs time, and the reverse. The **step** only sets the spacing between columns, not the resolution.

| Stream | Window setting | Real window | Frequency resolution |
|---|---|---|---|
| 22 kHz | 0.25 s | 0.31 s | 4.6 Hz |
| 22 kHz | 0.5 s | 0.63 s | 2.3 Hz |
| 22 kHz | 1 s | 1.26 s | 1.1 Hz |
| 1 kHz | 0.5 s | 0.51 s | 2.8 Hz |

**Averaging** (off by default): each column shows the mean power of the spectra over the chosen time (0.1–1 s). This gives less speckle, at the cost of time resolution: a feature spreads over about the averaging time plus `T`. Averaged columns are placed at the middle of their time span, so the right edge of the picture moves back by half the averaging time. For white noise, the spread of the dB values over columns drops from 5.6 dB (off) to 2.9 dB (0.5 s) and 2.2 dB (1 s).

The **colour scale** is fitted to the data once, or set by hand in ≡.

//! `ingest-bench`: measures the sample store with real signal from an XDF file.
//!
//! ```text
//! cargo run --release -p ingest-bench -- file.xdf [--stream ID] [--channels N]
//! ```
//!
//! 1. Loads 4 s of the busiest stream and tiles its channels up to N (default
//!    100), so the data has real statistics at the target channel count.
//! 2. Pushes 60 s of it through `Writer::push_interleaved` in LSL-sized chunks
//!    and reports ns per value and the CPU share at the stream's real rate.
//! 3. Compares against a plain-`f32` copy of the same kernel. That is the
//!    upper bound of what an `unsafe` `UnsafeCell` store could gain
//!    (design question §5.11: switch only if the gain exceeds 15 %).
//! 4. Times column queries (full recompute and incremental scrolling).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lslviz_core::store::{BLOCK, FANOUT};
use lslviz_core::{MinMax, Writer};
use lslviz_xdf::{SampleBlock, XdfFile};

const SECONDS_LOADED: f64 = 4.0;
const SECONDS_PUSHED: f64 = 60.0;
const HISTORY_SECONDS: f64 = 20.0;
const REPEATS: usize = 5;

fn main() -> Result<()> {
    let mut path = None;
    let mut stream_id = None;
    let mut channels = 100usize;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        // The next argument as text, for options that take a value.
        let mut value = || {
            args.next()
                .and_then(|v| v.into_string().ok())
                .unwrap_or_default()
        };
        if a == "--stream" {
            stream_id = Some(value().parse::<u32>().context("--stream needs an id")?);
        } else if a == "--channels" {
            channels = value().parse().context("--channels needs a number")?;
        } else {
            path = Some(PathBuf::from(a));
        }
    }
    let path = path.context("usage: ingest-bench <file.xdf> [--stream ID] [--channels N]")?;

    // --- 1. load real data ------------------------------------------------
    let xdf = XdfFile::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
    let stream = match stream_id {
        Some(id) => xdf
            .stream(id)
            .with_context(|| format!("no stream with id {id}"))?,
        None => xdf
            .streams
            .iter()
            .filter(|s| s.info.format.is_numeric())
            .max_by_key(|s| s.sample_count * s.info.channel_count as u64)
            .context("no numeric stream in file")?,
    };
    let rate = effective_rate(stream).unwrap_or(stream.info.nominal_srate);
    let src_ch = stream.info.channel_count;
    let want_samples = (SECONDS_LOADED * rate) as usize;
    let mut reader = xdf.sample_reader()?;
    let mut block = SampleBlock::new();
    let mut f32_buf = Vec::new();
    let mut source: Vec<f32> = Vec::with_capacity(want_samples * src_ch);
    for c in &stream.chunks {
        reader.read_chunk(&stream.info, c, &mut block)?;
        block.to_f32(&mut f32_buf);
        source.extend_from_slice(&f32_buf);
        if source.len() >= want_samples * src_ch {
            break;
        }
    }
    source.truncate(want_samples * src_ch);
    let n_loaded = source.len() / src_ch;
    // Tile to `channels`: channel k is source channel k % src_ch.
    let mut tiled = Vec::with_capacity(n_loaded * channels);
    for s in source.chunks_exact(src_ch) {
        tiled.extend((0..channels).map(|k| s[k % src_ch]));
    }
    drop(source);
    println!(
        "stream '{}' (id {}): {} ch, effective {:.1} Hz (header says {:.1}); \
         {:.1} s loaded, tiled to {} ch ({:.0} MB)",
        stream.info.name,
        stream.id,
        src_ch,
        rate,
        stream.info.nominal_srate,
        n_loaded as f64 / rate,
        channels,
        (tiled.len() * 4) as f64 / 1e6
    );

    let history = (HISTORY_SECONDS * rate) as usize;
    let values_per_sec = rate * channels as f64;
    println!(
        "real-time load: {:.2} M values/s; budget (10 % of a core): {:.1} ns/value\n",
        values_per_sec / 1e6,
        0.1e9 / values_per_sec
    );

    // --- 2./3. ingest -------------------------------------------------------
    let total_samples = (SECONDS_PUSHED * rate) as usize;
    println!(
        "ingest: {} s of data, median of {REPEATS} runs",
        SECONDS_PUSHED
    );
    println!(
        "  {:<32} {:>8} {:>12} {:>10} {:>12}",
        "variant", "chunk", "ns/value", "× budget", "core % @rt"
    );
    let probe = Writer::new(channels, history).reader();
    for chunk_ms in [1.0, 10.0, 100.0] {
        let chunk = ((chunk_ms / 1000.0 * rate) as usize).max(1);
        let atomic = median(|| {
            let mut w = Writer::new(channels, history);
            time_push(&tiled, channels, chunk, total_samples, |c| {
                w.push_interleaved(c)
            })
        });
        let plain = median(|| {
            let mut p = PlainStore::new(channels, probe.capacity(), probe.levels());
            time_push(&tiled, channels, chunk, total_samples, |c| {
                p.push_interleaved(c)
            })
        });
        for (name, d) in [
            ("AtomicU32 store (lslviz-core)", atomic),
            ("plain f32 (bound for unsafe)", plain),
        ] {
            let ns = d.as_secs_f64() * 1e9 / (total_samples * channels) as f64;
            println!(
                "  {:<32} {:>5} ms {:>12.2} {:>10.2} {:>11.2}%",
                name,
                chunk_ms,
                ns,
                ns / (0.1e9 / values_per_sec),
                ns * values_per_sec / 1e7
            );
        }
        let gain = 1.0 - plain.as_secs_f64() / atomic.as_secs_f64();
        println!(
            "  {:<32} {:>8} {:>11.1}%",
            "→ possible gain of unsafe",
            "",
            gain * 100.0
        );
    }

    // --- 4. queries ----------------------------------------------------------
    let mut w = Writer::new(channels, history);
    let chunk = (0.01 * rate) as usize;
    time_push(&tiled, channels, chunk, history + history / 10, |c| {
        w.push_interleaved(c)
    });
    let r = w.reader();
    println!(
        "\nstore: {} ch × {} samples ({:.1} s) + {} pyramid levels = {:.0} MB",
        channels,
        r.capacity(),
        r.capacity() as f64 / rate,
        r.levels(),
        r.memory_bytes() as f64 / 1e6
    );
    let width = 1920usize;
    let mut out = vec![MinMax::EMPTY; width];
    println!(
        "\nqueries: {channels} ch × {width} columns (full recompute = zoom/pan; median of {REPEATS})"
    );
    println!(
        "  {:<10} {:>10} {:>14} {:>16}",
        "window", "samp/col", "full frame", "per column"
    );
    for window_s in [20.0, 10.0, 1.0, 0.1] {
        let spc = window_s * rate / width as f64;
        let end = r.readable().end;
        let first = ((end as f64 - window_s * rate) / spc).ceil() as u64;
        let d = median(|| {
            let t = Instant::now();
            for ch in 0..channels {
                r.columns(ch, first, spc, &mut out);
                std::hint::black_box(&out);
            }
            t.elapsed()
        });
        println!(
            "  {:<10} {:>10.1} {:>11.2} ms {:>13.0} ns",
            format!("{window_s} s"),
            spc,
            d.as_secs_f64() * 1e3,
            d.as_secs_f64() * 1e9 / (channels * width) as f64
        );
    }
    // Steady scrolling at 60 fps: ~ rate/60 new samples per frame.
    let spc = 10.0 * rate / width as f64;
    let new_cols = ((rate / 60.0) / spc).ceil() as usize + 1;
    let end = r.readable().end;
    let first = (end as f64 / spc) as u64 - new_cols as u64;
    let d = median(|| {
        let t = Instant::now();
        for ch in 0..channels {
            r.columns(ch, first, spc, &mut out[..new_cols]);
            std::hint::black_box(&out);
        }
        t.elapsed()
    });
    println!(
        "  scrolling (10 s window, 60 fps): {new_cols} new columns × {channels} ch per frame: {:.1} µs",
        d.as_secs_f64() * 1e6
    );
    Ok(())
}

/// Effective rate from the chunk timestamps (the header can be wrong).
fn effective_rate(s: &lslviz_xdf::Stream) -> Option<f64> {
    let a = s.chunks.first()?.first_timestamp?;
    let last = s.chunks.last()?;
    let b = last.first_timestamp?;
    (b > a).then(|| (s.sample_count - u64::from(last.n_samples)) as f64 / (b - a))
}

/// Pushes `total` samples, cycling through `data` in chunks of `chunk`.
fn time_push(
    data: &[f32],
    ch: usize,
    chunk: usize,
    total: usize,
    mut push: impl FnMut(&[f32]),
) -> Duration {
    let n_data = data.len() / ch;
    let usable = n_data / chunk * chunk;
    let t = Instant::now();
    let mut done = 0;
    let mut at = 0;
    while done < total {
        push(&data[at * ch..(at + chunk) * ch]);
        done += chunk;
        at += chunk;
        if at >= usable {
            at = 0;
        }
    }
    t.elapsed()
}

fn median(mut f: impl FnMut() -> Duration) -> Duration {
    let mut v: Vec<Duration> = (0..REPEATS).map(|_| f()).collect();
    v.sort();
    v[REPEATS / 2]
}

/// The same algorithm as `lslviz_core::Writer::push_interleaved`, on plain
/// (non-atomic) storage. Benchmark-only: it is single-threaded and could
/// not be shared with readers without `unsafe`.
struct PlainStore {
    channels: usize,
    cap: usize,
    data: Vec<f32>,
    levels: Vec<(usize, Vec<MinMax>)>, // (blocks per channel, [ch][block])
    written: u64,
    pos: usize,
    partial: Vec<MinMax>,
}

impl PlainStore {
    fn new(channels: usize, cap: usize, n_levels: usize) -> Self {
        let levels = (0..n_levels)
            .map(|k| {
                let lcap = cap / (BLOCK * FANOUT.pow(k as u32));
                (lcap, vec![MinMax::EMPTY; channels * lcap])
            })
            .collect();
        PlainStore {
            channels,
            cap,
            data: vec![0.0; channels * cap],
            levels,
            written: 0,
            pos: 0,
            partial: vec![MinMax::EMPTY; channels],
        }
    }

    fn push_interleaved(&mut self, data: &[f32]) {
        let c = self.channels;
        let n = data.len() / c;
        let cap = self.cap;
        for ch in 0..c {
            let ring = &mut self.data[ch * cap..(ch + 1) * cap];
            let mut acc = self.partial[ch];
            let mut pos = self.pos;
            let mut idx = self.written;
            let mut s = 0;
            while s < n {
                let in_block = idx as usize % BLOCK;
                let len = (n - s).min(BLOCK - in_block);
                let src = data[s * c + ch..].iter().step_by(c);
                for (slot, &x) in ring[pos..pos + len].iter_mut().zip(src) {
                    *slot = x;
                    acc = acc.include(x);
                }
                s += len;
                idx += len as u64;
                pos += len;
                if pos == cap {
                    pos = 0;
                }
                if in_block + len == BLOCK {
                    let mut block = idx / BLOCK as u64 - 1;
                    let mut mm = acc;
                    for k in 0..self.levels.len() {
                        if k > 0 {
                            if block % FANOUT as u64 != FANOUT as u64 - 1 {
                                break;
                            }
                            block /= FANOUT as u64;
                            let (ccap, child) = &self.levels[k - 1];
                            mm = (0..FANOUT as u64).fold(MinMax::EMPTY, |a, i| {
                                let j = ((block * FANOUT as u64 + i) % *ccap as u64) as usize;
                                a.merge(child[ch * ccap + j])
                            });
                        }
                        let (lcap, level) = &mut self.levels[k];
                        level[ch * *lcap + (block % *lcap as u64) as usize] = mm;
                    }
                    acc = MinMax::EMPTY;
                }
            }
            self.partial[ch] = acc;
        }
        self.written += n as u64;
        self.pos = (self.pos + n) % cap;
    }
}

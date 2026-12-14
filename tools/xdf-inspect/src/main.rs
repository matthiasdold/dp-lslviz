//! `xdf-inspect`: lists the streams of an XDF file and measures how fast it
//! can be indexed and decoded.
//!
//! ```text
//! xdf-inspect <file.xdf>            index + stream table
//! xdf-inspect <file.xdf> --decode   also decode every chunk (throughput)
//! xdf-inspect <file.xdf> --dump ID   print the first and last samples of stream ID
//! ```
//!
//! Always run measurements with `--release`:
//! `cargo run --release -p xdf-inspect -- file.xdf --decode`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use lslviz_xdf::{SampleBlock, Stream, XdfFile};

// `anyhow::Result`: any error can bubble up with `?`; `.context(..)` adds
// a human-readable reason (Python: `raise ... from e`).
// messages, and replaces this once the crate registry is reachable.
fn main() -> Result<()> {
    let mut path: Option<PathBuf> = None;
    let mut decode = false;
    let mut dump: Option<u32> = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--decode" {
            decode = true;
        } else if arg == "--dump" {
            let id = args.next().and_then(|a| a.to_str()?.parse().ok());
            dump = Some(id.context("--dump needs a stream id")?);
        } else if path.is_none() {
            path = Some(PathBuf::from(arg));
        } else {
            bail!("usage: xdf-inspect <file.xdf> [--decode] [--dump ID]");
        }
    }
    let path = path.context("usage: xdf-inspect <file.xdf> [--decode] [--dump ID]")?;

    // Index twice: the first run may read from disk, the second shows the
    // cost with the file in the OS page cache.
    let t = Instant::now();
    let xdf = XdfFile::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
    let first = t.elapsed();
    let t = Instant::now();
    let xdf_again = XdfFile::open(&path)?;
    let second = t.elapsed();
    let n_chunks: usize = xdf.streams.iter().map(|s| s.chunks.len()).sum();
    assert_eq!(
        n_chunks,
        xdf_again
            .streams
            .iter()
            .map(|s| s.chunks.len())
            .sum::<usize>()
    );

    println!("{}", path.display());
    println!(
        "  {:.1} MB, {} streams, {} sample chunks, index: {} (first), {} (again)",
        xdf.file_len as f64 / 1e6,
        xdf.streams.len(),
        n_chunks,
        ms(first),
        ms(second),
    );
    if let Some(at) = xdf.damaged_at {
        println!("  WARNING: file damaged or truncated at byte {at}; data before it is usable");
    }
    if xdf.orphan_chunks > 0 {
        println!(
            "  {} chunks refer to a stream without a header",
            xdf.orphan_chunks
        );
    }
    println!();
    print_streams(&xdf.streams);

    if decode {
        println!();
        decode_all(&xdf)?;
    }
    if let Some(id) = dump {
        println!();
        dump_stream(&xdf, id)?;
    }
    Ok(())
}

/// Prints the first 3 and the last sample of a stream (at most 4 channels),
/// for comparing against another reader such as pyxdf.
fn dump_stream(xdf: &XdfFile, id: u32) -> Result<()> {
    let s = xdf
        .stream(id)
        .with_context(|| format!("no stream with id {id}"))?;
    let mut reader = xdf.sample_reader()?;
    let mut block = SampleBlock::new();
    let mut vals = Vec::new();
    let show = |block: &SampleBlock, i: usize, vals: &mut Vec<f32>| {
        let cc = block.channel_count.min(4);
        let v: Vec<String> = if block.to_f32(vals) {
            (0..cc)
                .map(|c| format!("{:.6}", vals[i * block.channel_count + c]))
                .collect()
        } else {
            (0..cc)
                .map(|c| format!("{:?}", block.string(i, c).unwrap_or("")))
                .collect()
        };
        println!("  t={:.6}  {}", block.timestamps[i], v.join(" "));
    };
    if let Some(c) = s.chunks.first() {
        reader.read_chunk(&s.info, c, &mut block)?;
        for i in 0..block.len().min(3) {
            show(&block, i, &mut vals);
        }
    }
    if let Some(c) = s.chunks.last() {
        reader.read_chunk(&s.info, c, &mut block)?;
        println!("  ...");
        show(&block, block.len() - 1, &mut vals);
    }
    Ok(())
}

fn print_streams(streams: &[Stream]) {
    println!(
        "  {:>3}  {:<28} {:<10} {:>5} {:>10} {:<8} {:>7} {:>11} {:>9} {:>10} {:>7}",
        "id",
        "name",
        "type",
        "ch",
        "rate Hz",
        "format",
        "chunks",
        "samples",
        "dur s",
        "eff. Hz",
        "offsets"
    );
    for s in streams {
        let (dur, eff) = duration_and_rate(s);
        println!(
            "  {:>3}  {:<28} {:<10} {:>5} {:>10} {:<8} {:>7} {:>11} {:>9} {:>10} {:>7}",
            s.id,
            truncate(&s.info.name, 28),
            truncate(&s.info.stream_type, 10),
            s.info.channel_count,
            if s.info.is_regular() {
                format!("{:.1}", s.info.nominal_srate)
            } else {
                "irregular".to_string()
            },
            s.info.format.as_str(),
            s.chunks.len(),
            s.sample_count,
            dur.map_or("-".into(), |d| format!("{d:.1}")),
            eff.map_or("-".into(), |e| format!("{e:.2}")),
            s.clock_offsets.len(),
        );
        if let Some(fit) = s.clock_fit() {
            println!(
                "       clock offset {:+.6} s, drift {:+.3} µs/s",
                fit.offset0,
                fit.slope * 1e6
            );
        }
        // `if let … && …`: a "let chain" (Rust 2024), like Python's
        // `if (x := f()) is not None and x != y:`.
        if let Some(footer_count) = s.footer.as_ref().and_then(|f| f.sample_count)
            && footer_count != s.sample_count
        {
            println!(
                "       footer says {footer_count} samples, chunks hold {}",
                s.sample_count
            );
        }
    }
}

/// Time from the first chunk's first sample to the last chunk's first sample
/// (good enough for a summary), and the effective rate over that time.
fn duration_and_rate(s: &Stream) -> (Option<f64>, Option<f64>) {
    let first = s.chunks.first().and_then(|c| c.first_timestamp);
    let last = s.chunks.last().and_then(|c| c.first_timestamp);
    let last_n = s.chunks.last().map_or(0, |c| u64::from(c.n_samples));
    match (first, last) {
        (Some(a), Some(b)) if b > a => {
            let samples_between = s.sample_count - last_n;
            (Some(b - a), Some(samples_between as f64 / (b - a)))
        }
        _ => (None, None),
    }
}

/// Decodes every chunk of every stream and converts numeric data to `f32`,
/// the same work the republisher plus ingest would do.
fn decode_all(xdf: &XdfFile) -> Result<()> {
    let mut reader = xdf.sample_reader()?;
    let mut block = SampleBlock::new();
    let mut f32_buf: Vec<f32> = Vec::new();
    println!(
        "  {:<28} {:>10} {:>12} {:>9} {:>10} {:>14}",
        "decode", "MB", "values", "ms", "GB/s", "× real time"
    );
    let mut total_bytes = 0u64;
    let mut total_time = Duration::ZERO;
    for s in &xdf.streams {
        let mut checksum = 0.0f64;
        let mut values = 0u64;
        let bytes: u64 = s.chunks.iter().map(|c| c.data_len).sum();
        let t = Instant::now();
        for c in &s.chunks {
            reader.read_chunk(&s.info, c, &mut block)?;
            if block.to_f32(&mut f32_buf) {
                values += f32_buf.len() as u64;
                // Touch the result so the compiler can't skip the work.
                checksum += f64::from(f32_buf.first().copied().unwrap_or(0.0));
            } else {
                values += (block.len() * block.channel_count) as u64;
            }
        }
        let el = t.elapsed();
        total_bytes += bytes;
        total_time += el;
        let (dur, _) = duration_and_rate(s);
        let realtime = dur.map_or("-".into(), |d| format!("{:.0}", d / el.as_secs_f64()));
        println!(
            "  {:<28} {:>10.1} {:>12} {:>9} {:>10.2} {:>14}",
            truncate(&s.info.name, 28),
            bytes as f64 / 1e6,
            values,
            ms(el),
            bytes as f64 / el.as_secs_f64() / 1e9,
            realtime,
        );
        std::hint::black_box(checksum);
    }
    println!(
        "  {:<28} {:>10.1} {:>12} {:>9} {:>10.2}",
        "total",
        total_bytes as f64 / 1e6,
        "",
        ms(total_time),
        total_bytes as f64 / total_time.as_secs_f64() / 1e9
    );
    Ok(())
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1e3)
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).chain(['…']).collect()
    }
}

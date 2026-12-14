//! One subscribed marker stream: its ingest thread and its event log.
//!
//! ```text
//! marker thread ── Inlet::pull_sample_strings / pull_chunk_f32 ──► MarkerWriter
//!                                                       MarkerLog ◄── every tile
//! ```
//!
//! Marker streams are irregular (rate 0) or string streams. String samples
//! become their label (several channels joined with " | "); numeric ones are
//! formatted. That allocates a little per marker, which is fine at marker
//! rates; the log itself never allocates.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lslviz_core::{MarkerLog, MarkerWriter};
use lslviz_lsl::{Inlet, LslError, StreamInfo};

use crate::ingest::StreamMeta;

/// How often the thread refreshes the clock offset.
const OFFSET_INTERVAL: Duration = Duration::from_secs(5);

/// A running marker subscription. Dropping it stops the thread without
/// waiting (it notices within 0.2 s), so the UI thread never blocks.
pub struct MarkerSubscription {
    pub log: MarkerLog,
    /// The source stopped sending; liblsl reconnects in the background.
    pub lost: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl MarkerSubscription {
    /// Starts the thread. `meta` is [`StreamMeta::of`] `info`, read
    /// beforehand on the discovery thread.
    pub fn start(info: StreamInfo, meta: &StreamMeta) -> Result<MarkerSubscription> {
        let writer = MarkerWriter::new();
        let log = writer.reader();
        let lost = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let name = meta.name.clone();
        let thread = {
            let (lost, stop) = (Arc::clone(&lost), Arc::clone(&stop));
            std::thread::Builder::new()
                .name(format!("markers {name}"))
                .spawn(move || {
                    ingest(&info, writer, &stop, &lost)
                        .with_context(|| format!("markers of {name}"))
                })
                .context("cannot start marker thread")?
        };
        Ok(MarkerSubscription {
            log,
            lost,
            stop,
            thread: Some(thread),
        })
    }

    /// True once the thread has ended (only on errors).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// The thread's error, once it has ended (doesn't wait otherwise).
    pub fn finish(mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        match self.thread.take() {
            Some(t) => t.join().expect("marker thread panicked"),
            None => Ok(()),
        }
    }
}

impl Drop for MarkerSubscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The marker thread. Blocks inside liblsl (pulls with a 0.2 s timeout), so
/// a quiet marker stream costs no CPU.
fn ingest(
    info: &StreamInfo,
    mut writer: MarkerWriter,
    stop: &AtomicBool,
    lost: &AtomicBool,
) -> Result<()> {
    let name = info.name();
    let c = info.channel_count().max(1);
    let numeric = info.channel_format().is_numeric();
    let mut inlet = Inlet::new(info, 5, true)?;
    inlet.open(5.0)?;
    let mut offset = inlet.time_correction(2.0).unwrap_or_else(|e| {
        log::warn!("{name}: no clock offset yet ({e}); assuming 0");
        0.0
    });
    log::info!("{name}: subscribed to markers");
    let mut next_offset = Instant::now() + OFFSET_INTERVAL;
    let mut was_lost = false;
    let mut labels = Vec::new();
    let mut data = vec![0.0f32; 64 * c];
    let mut ts = vec![0.0f64; 64];
    while !stop.load(Ordering::Relaxed) {
        let pulled = if numeric {
            inlet.pull_chunk_f32(&mut data, &mut ts, 0.2).map(|n| {
                for (t, values) in ts[..n].iter().zip(data.chunks_exact(c)) {
                    let label = values
                        .iter()
                        .map(|v| format!("{v}"))
                        .collect::<Vec<_>>()
                        .join(" | ");
                    writer.push(t + offset, &label);
                }
            })
        } else {
            inlet.pull_sample_strings(&mut labels, 0.2).map(|t| {
                if let Some(t) = t {
                    writer.push(t + offset, &labels.join(" | "));
                }
            })
        };
        match pulled {
            Ok(()) => {
                lost.store(false, Ordering::Relaxed);
                if was_lost {
                    log::info!("{name}: recovered");
                    was_lost = false;
                }
            }
            Err(LslError::Lost) => {
                if !was_lost {
                    log::warn!("{name}: connection lost, waiting for the source to return");
                    was_lost = true;
                }
                lost.store(true, Ordering::Relaxed);
            }
            Err(e) => return Err(e.into()),
        }
        if Instant::now() >= next_offset {
            if let Ok(o) = inlet.time_correction(0.1) {
                offset = o;
            }
            next_offset += OFFSET_INTERVAL;
        }
    }
    log::debug!("{name}: unsubscribed");
    Ok(())
}

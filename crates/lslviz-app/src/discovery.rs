//! Finding LSL streams without blocking the UI thread.
//!
//! `resolve_all` waits about a second for streams to answer, far too long
//! for a frame, and the UI thread must never call liblsl (AGENTS.md). A
//! background thread does the resolving on request and hands the result back
//! through a channel; the UI checks the channel once per frame (`try_recv`,
//! never waits).
//!
//! The thread also reads each stream's metadata, and it frees stream
//! handles the window no longer needs ([`Discovery::recycle`]), so the UI
//! thread never calls into liblsl at all.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use anyhow::{Context, Result};
use lslviz_lsl::{Lsl, StreamInfo, resolve_all};

use crate::ingest::StreamMeta;

/// Seconds a lookup waits for streams to answer.
const WAIT_S: f64 = 1.0;

/// A stream found on the network.
pub struct Found {
    pub meta: StreamMeta,
    /// Can be shown as traces (regular rate, numeric).
    pub is_trace: bool,
    /// liblsl's handle, needed to subscribe.
    pub info: StreamInfo,
}

pub type Lookup = Result<Vec<Found>, String>;

/// What the window asks the discovery thread to do.
enum Request {
    Lookup,
    /// Free these stream handles (destroying a `StreamInfo` calls liblsl).
    Drop(Vec<Found>),
}

pub struct Discovery {
    request: Sender<Request>,
    results: Receiver<Lookup>,
    busy: bool,
}

impl Discovery {
    /// Starts the lookup thread; it sleeps until [`Discovery::refresh`].
    ///
    /// `wake` is called after each lookup, so the window can redraw at once
    /// instead of polling. `impl Fn() + Send + 'static` means "any function
    /// or closure without arguments that may move to another thread and
    /// borrows nothing temporary" (Python analogy: passing a callback).
    pub fn start(lsl: Lsl, wake: impl Fn() + Send + 'static) -> Result<Discovery> {
        let (request, requests) = channel::<Request>();
        let (send, results) = channel();
        std::thread::Builder::new()
            .name("discovery".into())
            .spawn(move || {
                crate::telemetry::background_thread();
                // Blocks until a request arrives; ends when the Discovery
                // (and with it `request`) is dropped.
                for req in requests {
                    if let Request::Drop(old) = req {
                        drop(old);
                        continue;
                    }
                    let lookup = resolve_all(&lsl, WAIT_S)
                        .map(|infos| {
                            let mut found: Vec<Found> = infos
                                .into_iter()
                                .map(|info| {
                                    let meta = StreamMeta::of(&info);
                                    let is_trace = meta.is_trace(&info);
                                    Found {
                                        meta,
                                        is_trace,
                                        info,
                                    }
                                })
                                .collect();
                            found.sort_by(|a, b| {
                                (&a.meta.hostname, &a.meta.name)
                                    .cmp(&(&b.meta.hostname, &b.meta.name))
                            });
                            found
                        })
                        .map_err(|e| e.to_string());
                    if send.send(lookup).is_err() {
                        break;
                    }
                    wake();
                }
            })
            .context("cannot start discovery thread")?;
        Ok(Discovery {
            request,
            results,
            busy: false,
        })
    }

    /// Starts a lookup unless one is running.
    pub fn refresh(&mut self) {
        if !self.busy && self.request.send(Request::Lookup).is_ok() {
            self.busy = true;
        }
    }

    /// Hands stream handles back so they are freed on the discovery thread.
    pub fn recycle(&self, found: Vec<Found>) {
        if !found.is_empty() {
            // If the thread is gone, the handles are freed here instead.
            let _ = self.request.send(Request::Drop(found));
        }
    }

    /// A lookup is running.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// The result of the last lookup, once it is there. Never waits.
    pub fn poll(&mut self) -> Option<Lookup> {
        match self.results.try_recv() {
            Ok(lookup) => {
                self.busy = false;
                Some(lookup)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.busy = false;
                Some(Err("discovery thread ended".into()))
            }
        }
    }
}

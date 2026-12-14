//! Sending log records to a Python logging receiver over TCP.
//!
//! Wire format of Python's `logging.handlers.SocketHandler` (default port
//! 9020): each record is a 4-byte **big-endian** length, then a pickled dict
//! of the `LogRecord` attributes. The receiver rebuilds the record with
//! `logging.makeLogRecord(dict)` and hands it to
//! `logging.getLogger(record.name)`, so the Python side filters, formats
//! and stores our records like its own.
//!
//! The network must never slow down the threads that log (ingest threads
//! included), so they only *queue* the finished frame (`try_send`, never
//! waits). One background thread owns the socket:
//! - The queue is bounded (`QUEUE`). When it is full, records are dropped and
//!   counted, so memory stays flat even if the receiver hangs.
//! - Like Python's SocketHandler, a failed connection is retried after 1 s,
//!   then 2, 4, … up to 30 s. Records logged meanwhile are dropped.

use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Records waiting for the socket thread. About 0.5 kB each, so at most
/// about 0.5 MB.
const QUEUE: usize = 1024;
const RETRY_START: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// Bounds every connect and write, so a hung receiver cannot block exit.
const IO_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) enum Msg {
    Frame(Vec<u8>),
    Shutdown,
}

/// The logging threads' end of the queue.
pub(crate) struct Sender {
    tx: SyncSender<Msg>,
}

impl Sender {
    /// Queues a frame without waiting. `false` if it had to be dropped.
    pub(crate) fn try_send(&self, frame: Vec<u8>) -> bool {
        self.tx.try_send(Msg::Frame(frame)).is_ok()
    }

    /// Asks the socket thread to send what is queued and stop. Waits only
    /// for room in the queue, which the thread empties within a few seconds
    /// at worst (writes time out after `IO_TIMEOUT`).
    pub(crate) fn shutdown(&self) {
        let _ = self.tx.send(Msg::Shutdown);
    }

    /// True if the queue is full right now (only used in tests).
    #[cfg(test)]
    pub(crate) fn is_full(&self) -> bool {
        matches!(
            self.tx.try_send(Msg::Shutdown),
            Err(std::sync::mpsc::TrySendError::Full(_))
        )
    }
}

/// Starts the socket thread for `addr` (`host:port`).
pub(crate) fn start(addr: String) -> io::Result<(Sender, JoinHandle<()>)> {
    let (tx, rx) = sync_channel(QUEUE);
    let handle = std::thread::Builder::new()
        .name("log-socket".into())
        .spawn(move || run(&addr, &rx))?;
    Ok((Sender { tx }, handle))
}

fn run(addr: &str, rx: &Receiver<Msg>) {
    let mut conn: Option<TcpStream> = None;
    let mut retry_at = Instant::now();
    let mut delay = RETRY_START;
    let mut complained = false;
    // `for msg in rx` blocks until a message arrives: no polling, no CPU
    // while nothing is logged. It ends when every Sender is gone.
    for msg in rx {
        let frame = match msg {
            Msg::Frame(frame) => frame,
            Msg::Shutdown => break,
        };
        if conn.is_none() {
            if Instant::now() < retry_at {
                continue; // waiting before the next attempt: drop, as Python does
            }
            match connect(addr) {
                Ok(stream) => {
                    if complained {
                        crate::internal_note(&format!("connected to log receiver {addr}"));
                    }
                    conn = Some(stream);
                    delay = RETRY_START;
                    complained = false;
                }
                Err(e) => {
                    if !complained {
                        crate::internal_note(&format!(
                            "log receiver {addr} unreachable ({e}); retrying, records are dropped meanwhile"
                        ));
                        complained = true;
                    }
                    retry_at = Instant::now() + delay;
                    delay = (delay * 2).min(RETRY_MAX);
                    continue;
                }
            }
        }
        if let Some(stream) = &mut conn
            && stream.write_all(&frame).is_err()
        {
            // Receiver went away. Like Python, try again with the next record.
            conn = None;
            retry_at = Instant::now();
        }
    }
}

fn connect(addr: &str) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for a in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, IO_TIMEOUT) {
            Ok(s) => {
                s.set_write_timeout(Some(IO_TIMEOUT))?;
                s.set_nodelay(true)?; // send each record now, not batched by Nagle
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Prefixes `pickle` with its length as Python's `struct.pack(">L", n)`.
pub(crate) fn frame(pickle_body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(&[0; 4]);
    pickle_body(&mut out);
    let n = u32::try_from(out.len() - 4).unwrap_or(u32::MAX);
    out[..4].copy_from_slice(&n.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_has_big_endian_length_prefix() {
        let f = frame(|out| out.extend_from_slice(&[7; 300]));
        assert_eq!(&f[..4], &[0, 0, 1, 44]);
        assert_eq!(f.len(), 304);
    }

    #[test]
    fn full_queue_drops_instead_of_blocking() {
        // A queue nobody empties: no thread, so nothing is ever sent.
        let (tx, _rx) = sync_channel(QUEUE);
        let s = Sender { tx };
        for _ in 0..QUEUE {
            assert!(s.try_send(Vec::new()));
        }
        assert!(s.is_full());
        assert!(!s.try_send(Vec::new()), "must drop, not wait");
    }
}

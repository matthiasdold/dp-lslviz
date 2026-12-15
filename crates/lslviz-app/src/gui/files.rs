//! File I/O for workspace and settings files, off the UI thread.
//!
//! AGENTS.md: the UI thread never does I/O. Reading or writing a small file
//! usually takes microseconds, but on a network share or a sleeping disk
//! it can take seconds, and the window would freeze meanwhile. So each
//! read or write runs on a short-lived helper thread, and the UI picks up
//! the result in a later frame ([`Job::poll`]).

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;

/// The state of a [`Job`].
pub enum Poll<T> {
    Running,
    Done(T),
    /// The helper thread ended without a result (it couldn't start, or it
    /// panicked).
    Lost,
}

/// One piece of work on a helper thread. (Python analogy: a
/// `concurrent.futures.Future` that the UI checks with `done()` each frame
/// instead of waiting on `result()`.)
pub struct Job<T> {
    result: Receiver<T>,
}

impl<T: Send + 'static> Job<T> {
    /// Runs `work` on a new thread; `ctx` is woken when it is done.
    ///
    /// `impl FnOnce() -> T + Send + 'static`: any closure that can be called
    /// once, may move to another thread (`Send`) and borrows nothing from
    /// the caller (`'static`: it owns what it uses).
    pub fn spawn(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Job<T> {
        let (tx, result) = mpsc::channel();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new()
            .name("file-io".into())
            .spawn(move || {
                crate::telemetry::background_thread();
                let _ = tx.send(work());
                ctx.request_repaint();
            });
        if let Err(e) = started {
            // The closure (and `tx`) is dropped: `poll` reports `Lost`.
            log::error!("cannot start a file thread: {e}");
        }
        Job { result }
    }

    /// The result, if there is one yet. Never waits.
    pub fn poll(&self) -> Poll<T> {
        match self.result.try_recv() {
            Ok(v) => Poll::Done(v),
            Err(TryRecvError::Empty) => Poll::Running,
            Err(TryRecvError::Disconnected) => Poll::Lost,
        }
    }
}

/// Writes `text` to `path` atomically: to a temporary file next to it,
/// flushed to disk, then renamed over `path`. A crash leaves either the
/// old or the new file, never half of one (UI.md §5.2). Creates missing
/// folders.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("no file name"))?;
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    // Replaces an existing file on all three systems (on Windows through
    // `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`).
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_the_file_and_leaves_no_temporary() {
        let dir = std::env::temp_dir().join(format!("lslviz-files-{}", std::process::id()));
        let path = dir.join("sub").join("a.workspace.yaml");
        write_atomic(&path, "one").expect("first write");
        write_atomic(&path, "two").expect("second write");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "two");
        let left: Vec<_> = std::fs::read_dir(path.parent().expect("dir"))
            .expect("list")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        std::fs::remove_dir_all(&dir).expect("clean up");
    }
}

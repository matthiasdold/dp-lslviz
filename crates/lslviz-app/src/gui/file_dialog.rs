//! A native file dialog (`rfd`) that doesn't block the UI.
//!
//! `rfd`'s blocking dialog would freeze the window until the user picks a
//! file, and on macOS it may only run on the main thread. So the dialog is
//! *created* on the UI thread (the async dialog is a future: a pending
//! object, created but not yet awaited), and a helper thread waits for it
//! with `pollster::block_on` (like `asyncio.run` on that thread). The
//! answer comes back over a channel that the UI checks every frame.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;

/// What the user did with the dialog.
pub enum Answer {
    /// Still open.
    Waiting,
    /// Chose a file, or cancelled (`None`).
    Done(Option<PathBuf>),
    /// The dialog thread ended without an answer.
    Failed,
}

pub struct FileDialog {
    answer: Receiver<Option<PathBuf>>,
}

impl FileDialog {
    /// "Open": pick an existing file of type `filter` (`(name, extensions)`),
    /// starting in `dir` if given. `ctx` is woken when the user has chosen,
    /// so the window needn't repaint while it waits.
    pub fn open(
        ctx: &egui::Context,
        title: &str,
        filter: (&str, &[&str]),
        dir: Option<&Path>,
    ) -> std::io::Result<FileDialog> {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(title)
            .add_filter(filter.0, filter.1);
        if let Some(dir) = dir {
            dialog = dialog.set_directory(dir);
        }
        Self::wait(ctx, dialog.pick_file())
    }

    /// "Save as": choose a file name (it may not exist yet), proposing
    /// `name` in `dir`.
    pub fn save(
        ctx: &egui::Context,
        title: &str,
        filter: (&str, &[&str]),
        dir: Option<&Path>,
        name: &str,
    ) -> std::io::Result<FileDialog> {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(title)
            .add_filter(filter.0, filter.1)
            .set_file_name(name);
        if let Some(dir) = dir {
            dialog = dialog.set_directory(dir);
        }
        Self::wait(ctx, dialog.save_file())
    }

    /// Waits for the dialog's future on a helper thread.
    fn wait(
        ctx: &egui::Context,
        future: impl Future<Output = Option<rfd::FileHandle>> + Send + 'static,
    ) -> std::io::Result<FileDialog> {
        let (tx, answer) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let picked = pollster::block_on(future).map(|f| f.path().to_path_buf());
                let _ = tx.send(picked);
                ctx.request_repaint();
            })?;
        Ok(FileDialog { answer })
    }

    /// The answer, if there is one yet. Never waits.
    pub fn poll(&self) -> Answer {
        match self.answer.try_recv() {
            Err(TryRecvError::Empty) => Answer::Waiting,
            Ok(picked) => Answer::Done(picked),
            Err(TryRecvError::Disconnected) => Answer::Failed,
        }
    }
}

/// Where dialogs start: the working directory the app was started in, or
/// else the folder of the executable.
pub fn start_dir() -> Option<PathBuf> {
    std::env::current_dir().ok().or_else(|| {
        let exe = std::env::current_exe().ok()?;
        exe.parent().map(Path::to_path_buf)
    })
}

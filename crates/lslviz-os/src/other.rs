//! Fallback for operating systems without a module of their own: nothing is
//! known, and priorities stay as they are.

use std::io;

pub fn process_cpu_seconds() -> Option<f64> {
    None
}

pub fn resident_bytes() -> Option<u64> {
    None
}

pub fn lower_current_thread_priority() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

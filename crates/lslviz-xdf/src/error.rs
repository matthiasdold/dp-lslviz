//! The error type of this crate.

use std::io;

/// Everything that can go wrong while reading an XDF file.
///
/// Rust analogy for Python developers: an `enum` with data is like a small
/// family of exception classes, but the compiler forces every `match` to handle
/// all of them. `#[derive(thiserror::Error)]` writes the `Display` and `Error`
/// boilerplate for us; `#[error("...")]` is the message (like `__str__`), and
/// `#[from]` lets the `?` operator convert an `io::Error` automatically.
#[derive(Debug, thiserror::Error)]
pub enum XdfError {
    /// The operating system reported an I/O error.
    ///
    /// `transparent`: show the inner error's own message instead of repeating
    /// it, so "Caused by:" chains don't print it twice.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The file doesn't start with `XDF:`.
    #[error("not an XDF file (missing 'XDF:' magic)")]
    NotXdf,
    /// The bytes at `offset` don't follow the XDF format.
    #[error("malformed XDF at byte {offset}: {what}")]
    Malformed {
        /// Byte offset in the file where the problem was found.
        offset: u64,
        /// What was expected.
        what: &'static str,
    },
    /// A stream header names a channel format we don't know.
    #[error("unsupported channel format '{0}'")]
    UnsupportedFormat(String),
    /// A chunk refers to a stream id that has no stream header.
    #[error("unknown stream id {0}")]
    UnknownStream(u32),
}

/// Shorthand used throughout the crate.
pub type Result<T> = std::result::Result<T, XdfError>;

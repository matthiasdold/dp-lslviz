//! Errors of this crate.

use std::path::PathBuf;

/// Everything that can go wrong when loading or using liblsl.
#[derive(Debug, thiserror::Error)]
pub enum LslError {
    /// liblsl was not found (or failed to load) at any of the searched places.
    #[error(
        "liblsl could not be loaded. Run `cargo fetch-liblsl`, or set {var} to the \
         library file. Tried:\n{tried}",
        var = crate::LIBRARY_ENV_VAR,
        tried = .attempts.iter().map(|(p, e)| format!("  {}: {e}", p.display())).collect::<Vec<_>>().join("\n")
    )]
    NotFound {
        /// Every candidate with the reason it failed.
        attempts: Vec<(PathBuf, String)>,
    },
    /// The library loaded but lacks a function we need (too old or not liblsl).
    #[error("{path} is not a usable liblsl: missing function `{symbol}`")]
    MissingSymbol {
        /// The library file.
        path: PathBuf,
        /// The missing C function.
        symbol: String,
    },
    /// A text argument contained a NUL byte, which C strings can't hold.
    #[error("text contains a NUL byte: {0:?}")]
    Nul(String),
    /// A stream description in XML that liblsl rejected (its reason).
    #[error("invalid stream description: {0}")]
    InvalidXml(String),
    /// liblsl returned no object (it logs the reason itself).
    #[error("liblsl could not create the {0}")]
    Create(&'static str),
    /// The operation timed out.
    #[error("liblsl operation timed out")]
    Timeout,
    /// The stream source was lost (and could not be recovered).
    #[error("the LSL stream was lost")]
    Lost,
    /// An argument had the wrong format or length.
    #[error("invalid argument to liblsl")]
    Argument,
    /// Some other error inside liblsl.
    #[error("internal liblsl error ({0})")]
    Internal(i32),
}

impl LslError {
    /// Maps a liblsl error code (`lsl_error_code_t`) to an error; `0` is OK.
    pub(crate) fn check(code: i32) -> Result<(), LslError> {
        match code {
            0 => Ok(()),
            -1 => Err(LslError::Timeout),
            -2 => Err(LslError::Lost),
            -3 => Err(LslError::Argument),
            c => Err(LslError::Internal(c)),
        }
    }
}

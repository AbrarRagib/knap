//! Error types for `ctxpack`.

use std::path::PathBuf;

/// Errors produced while walking, packing, or rendering a repository.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The root path does not exist or is not a directory.
    #[error("root {0} is not a directory")]
    NotADirectory(PathBuf),

    /// An I/O failure tied to a specific path.
    #[error("io error at {path}")]
    Io {
        /// The path being read when the failure occurred.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A user-supplied glob pattern could not be compiled.
    #[error("invalid glob pattern {pattern:?}")]
    Glob {
        /// The offending pattern, verbatim.
        pattern: String,
        /// The underlying `globset` error.
        #[source]
        source: globset::Error,
    },

    /// The directory traversal itself failed.
    #[error("walk failed")]
    Walk(#[from] ignore::Error),

    /// JSON rendering failed.
    #[error("json serialization failed")]
    Json(#[from] serde_json::Error),

    /// Writing rendered output failed.
    #[error("write failed")]
    Write(#[source] std::io::Error),
}

/// Convenience alias for results returned by this crate.
pub type Result<T> = std::result::Result<T, Error>;

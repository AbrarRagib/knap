//! Pack a repository into an LLM context window, under a hard token budget.
//!
//! The pipeline is four stages, each usable on its own:
//!
//! 1. [`walk`] — traverse the tree, honour `.gitignore`, drop binaries, read
//!    and token-count what survives (in parallel).
//! 2. [`rank`] — score each file's relevance from its path.
//! 3. [`pack`] — greedily fill the budget by value density.
//! 4. [`render`] — emit Markdown, XML, or JSON.
//!
//! # Example
//!
//! ```no_run
//! use ctxpack::{run, Format, Options};
//!
//! let out = run(&Options {
//!     budget: 50_000,
//!     ..Options::for_root(".")
//! })?;
//! print!("{}", ctxpack::render::to_string(&out, ".".as_ref(), Format::Markdown)?);
//! # Ok::<(), ctxpack::Error>(())
//! ```

pub mod error;
pub mod pack;
pub mod rank;
pub mod render;
pub mod tokens;
pub mod walk;

use std::path::{Path, PathBuf};

pub use error::{Error, Result};
pub use pack::Packed;
pub use render::Format;
pub use tokens::{CharRatio, Heuristic, TokenCounter};
pub use walk::{Skip, SkipReason, SourceFile, WalkOptions, DEFAULT_MAX_FILE_BYTES};

/// Everything [`run`] needs: a walk configuration plus a budget.
#[derive(Debug, Clone)]
pub struct Options {
    /// How to find candidate files.
    pub walk: WalkOptions,
    /// Maximum tokens to emit. Use `usize::MAX` for unlimited.
    pub budget: usize,
}

impl Options {
    /// Default options rooted at `root`, with a 100k budget.
    #[must_use]
    pub fn for_root(root: impl AsRef<Path>) -> Self {
        Self {
            walk: WalkOptions {
                root: root.as_ref().to_path_buf(),
                ..WalkOptions::default()
            },
            budget: 100_000,
        }
    }

    /// The root being packed.
    #[must_use]
    pub fn root(&self) -> &PathBuf {
        &self.walk.root
    }
}

/// Walk, rank, and pack a repository using the default [`Heuristic`] counter.
///
/// # Errors
///
/// See [`walk::collect`].
pub fn run(opts: &Options) -> Result<Packed> {
    run_with(opts, &Heuristic)
}

/// Like [`run`], but with a caller-supplied token counter.
///
/// Use this to plug in a real BPE tokenizer when an estimate will not do.
///
/// # Errors
///
/// See [`walk::collect`].
pub fn run_with<C: TokenCounter>(opts: &Options, counter: &C) -> Result<Packed> {
    let (files, walk_skips) = walk::collect(&opts.walk, counter)?;
    let packed = pack::pack(files, opts.budget);
    Ok(pack::with_walk_skips(packed, walk_skips))
}

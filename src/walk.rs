//! Discovering and reading candidate files.
//!
//! The walk is single-threaded (directory traversal is syscall-bound and rarely
//! the bottleneck); reading, decoding, and token-counting are done in parallel
//! across a Rayon pool, which is where the time actually goes.

use std::fs;
use std::path::{Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use rayon::prelude::*;

use crate::error::{Error, Result};
use crate::rank;
use crate::tokens::TokenCounter;

/// How many leading bytes are inspected when deciding if a file is binary.
const SNIFF_BYTES: usize = 8192;

/// Default ceiling on individual file size, in bytes.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1024 * 1024;

/// A file that survived filtering, read into memory and scored.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Path as given to the reader.
    pub path: PathBuf,
    /// Path relative to the walk root. This is what gets rendered and scored.
    pub rel: PathBuf,
    /// Size on disk in bytes.
    pub bytes: usize,
    /// Decoded UTF-8 contents.
    pub contents: String,
    /// Estimated token cost.
    pub tokens: usize,
    /// Relevance value, from [`crate::rank::value`].
    pub value: f64,
    /// Whether the user pinned this file, forcing it into the output.
    pub pinned: bool,
}

impl SourceFile {
    /// Value per token; the packing order.
    #[must_use]
    pub fn density(&self) -> f64 {
        if self.tokens == 0 {
            0.0
        } else {
            self.value / self.tokens as f64
        }
    }
}

/// Why a candidate file did not make it into the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Larger than the configured maximum.
    TooLarge,
    /// Contains NUL bytes in its first few kilobytes.
    Binary,
    /// Not valid UTF-8.
    NotUtf8,
    /// Could not be opened or read.
    Unreadable,
    /// Ranked too low to fit in the remaining budget.
    OverBudget,
}

impl SkipReason {
    /// A short human-readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TooLarge => "too large",
            Self::Binary => "binary",
            Self::NotUtf8 => "not utf-8",
            Self::Unreadable => "unreadable",
            Self::OverBudget => "over budget",
        }
    }
}

/// A file that was considered and rejected.
#[derive(Debug, Clone)]
pub struct Skip {
    /// Path relative to the walk root.
    pub rel: PathBuf,
    /// Why it was rejected.
    pub reason: SkipReason,
    /// Token cost, if it got far enough to be measured.
    pub tokens: usize,
}

/// Configuration for [`collect`].
#[derive(Debug, Clone)]
pub struct WalkOptions {
    /// Directory to walk.
    pub root: PathBuf,
    /// If non-empty, only paths matching one of these globs are considered.
    pub include: Vec<String>,
    /// Paths matching any of these globs are dropped.
    pub exclude: Vec<String>,
    /// Paths matching any of these globs bypass ranking and are always emitted.
    pub pin: Vec<String>,
    /// Include dotfiles.
    pub hidden: bool,
    /// Honour `.gitignore`, `.ignore`, and friends.
    pub respect_ignore: bool,
    /// Follow symbolic links.
    pub follow_links: bool,
    /// Reject files larger than this many bytes.
    pub max_file_bytes: u64,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            include: Vec::new(),
            exclude: Vec::new(),
            pin: Vec::new(),
            hidden: false,
            respect_ignore: true,
            follow_links: false,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

/// Compile a list of glob patterns.
///
/// A pattern containing no `/` is matched against the file name at any depth,
/// so `*.rs` behaves the way people expect rather than only matching top-level
/// files. Returns `None` when the list is empty, meaning "no opinion".
fn build_globs(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let expanded = if pattern.contains('/') {
            pattern.clone()
        } else {
            format!("**/{pattern}")
        };
        let glob = Glob::new(&expanded).map_err(|source| Error::Glob {
            pattern: pattern.clone(),
            source,
        })?;
        builder.add(glob);
    }
    let set = builder.build().map_err(|source| Error::Glob {
        pattern: patterns.join(","),
        source,
    })?;
    Ok(Some(set))
}

/// Heuristic binary detection: a NUL byte in the first [`SNIFF_BYTES`] bytes.
///
/// This is what `git` does, and it is right often enough that the alternative
/// (content-type sniffing) is not worth the dependency.
fn looks_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(SNIFF_BYTES)].contains(&0)
}

/// A file that passed filtering but has not been read from disk yet.
struct Candidate {
    path: PathBuf,
    rel: PathBuf,
    pinned: bool,
}

/// Traverse the tree and decide what is worth reading.
///
/// Kept separate from [`collect`] because this half is syscall-bound and
/// single-threaded, while the reading half is parallel. Splitting them also
/// means `pin` is matched exactly once per file rather than again inside the
/// parallel closure.
fn gather_candidates(
    opts: &WalkOptions,
    include: Option<&GlobSet>,
    exclude: Option<&GlobSet>,
    pin: Option<&GlobSet>,
) -> Result<(Vec<Candidate>, Vec<Skip>)> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut skips: Vec<Skip> = Vec::new();

    let walker = WalkBuilder::new(&opts.root)
        .hidden(!opts.hidden)
        .git_ignore(opts.respect_ignore)
        .git_global(opts.respect_ignore)
        .git_exclude(opts.respect_ignore)
        .ignore(opts.respect_ignore)
        .parents(opts.respect_ignore)
        // Without this, `.gitignore` is only honoured inside a real git
        // checkout. People pack tarballs and vendored trees too, and a
        // `.gitignore` sitting right there means what it says.
        .require_git(false)
        .follow_links(opts.follow_links)
        .build();

    for entry in walker {
        let entry = entry?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path().to_path_buf();
        let rel = path.strip_prefix(&opts.root).unwrap_or(&path).to_path_buf();

        if exclude.is_some_and(|set| set.is_match(&rel)) {
            continue;
        }
        // A pin overrides `include` and the size ceiling, but never the budget.
        let pinned = pin.is_some_and(|set| set.is_match(&rel));
        if !pinned && include.is_some_and(|set| !set.is_match(&rel)) {
            continue;
        }

        let size = entry.metadata().map_or(0, |m| m.len());
        if size > opts.max_file_bytes && !pinned {
            skips.push(Skip {
                rel,
                reason: SkipReason::TooLarge,
                tokens: 0,
            });
            continue;
        }
        candidates.push(Candidate { path, rel, pinned });
    }
    Ok((candidates, skips))
}

/// Read one candidate, decode it, and score it. Runs on the Rayon pool.
fn read_candidate<C: TokenCounter>(
    candidate: Candidate,
    counter: &C,
) -> std::result::Result<SourceFile, Skip> {
    let Candidate { path, rel, pinned } = candidate;

    let Ok(raw) = fs::read(&path) else {
        return Err(Skip {
            rel,
            reason: SkipReason::Unreadable,
            tokens: 0,
        });
    };
    if looks_binary(&raw) {
        return Err(Skip {
            rel,
            reason: SkipReason::Binary,
            tokens: 0,
        });
    }
    let bytes = raw.len();
    let Ok(contents) = String::from_utf8(raw) else {
        return Err(Skip {
            rel,
            reason: SkipReason::NotUtf8,
            tokens: 0,
        });
    };

    let tokens = counter.count(&contents);
    let value = rank::value(&rel, tokens);
    Ok(SourceFile {
        path,
        rel,
        bytes,
        contents,
        tokens,
        value,
        pinned,
    })
}

/// Walk `opts.root`, read every surviving file, and score it.
///
/// Returns the readable files alongside everything that was rejected. Ordering
/// of both vectors is deterministic (sorted by relative path), regardless of
/// filesystem or thread scheduling.
///
/// # Errors
///
/// Returns [`Error::NotADirectory`] if the root is missing, or [`Error::Glob`]
/// if any user-supplied pattern fails to compile. Per-file I/O failures are
/// reported as [`SkipReason::Unreadable`] rather than aborting the walk.
pub fn collect<C: TokenCounter>(
    opts: &WalkOptions,
    counter: &C,
) -> Result<(Vec<SourceFile>, Vec<Skip>)> {
    if !opts.root.is_dir() {
        return Err(Error::NotADirectory(opts.root.clone()));
    }

    let include = build_globs(&opts.include)?;
    let exclude = build_globs(&opts.exclude)?;
    let pin = build_globs(&opts.pin)?;

    let (candidates, mut skips) =
        gather_candidates(opts, include.as_ref(), exclude.as_ref(), pin.as_ref())?;

    // Reading and token-counting dominate; do them in parallel.
    let results: Vec<std::result::Result<SourceFile, Skip>> = candidates
        .into_par_iter()
        .map(|candidate| read_candidate(candidate, counter))
        .collect();

    let mut files = Vec::with_capacity(results.len());
    for result in results {
        match result {
            Ok(file) => files.push(file),
            Err(skip) => skips.push(skip),
        }
    }

    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    skips.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((files, skips))
}

/// Convenience wrapper: walk `root` with default options.
///
/// # Errors
///
/// See [`collect`].
pub fn collect_default<C: TokenCounter>(
    root: impl AsRef<Path>,
    counter: &C,
) -> Result<(Vec<SourceFile>, Vec<Skip>)> {
    let opts = WalkOptions {
        root: root.as_ref().to_path_buf(),
        ..WalkOptions::default()
    };
    collect(&opts, counter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_pattern_matches_at_any_depth() {
        let set = build_globs(&["*.rs".to_string()]).unwrap().unwrap();
        assert!(set.is_match(Path::new("main.rs")));
        assert!(set.is_match(Path::new("src/deep/main.rs")));
        assert!(!set.is_match(Path::new("src/main.py")));
    }

    #[test]
    fn anchored_pattern_stays_anchored() {
        let set = build_globs(&["src/*.rs".to_string()]).unwrap().unwrap();
        assert!(set.is_match(Path::new("src/main.rs")));
        assert!(!set.is_match(Path::new("other/main.rs")));
    }

    #[test]
    fn empty_pattern_list_is_no_opinion() {
        assert!(build_globs(&[]).unwrap().is_none());
    }

    #[test]
    fn bad_pattern_is_reported_with_the_pattern() {
        let err = build_globs(&["[".to_string()]).unwrap_err();
        assert!(matches!(err, Error::Glob { .. }));
        assert!(err.to_string().contains('['));
    }

    #[test]
    fn nul_bytes_mean_binary() {
        assert!(looks_binary(b"abc\0def"));
        assert!(!looks_binary(b"fn main() {}"));
        assert!(!looks_binary(b""));
    }

    #[test]
    fn only_the_sniff_window_is_inspected() {
        let mut v = vec![b'a'; SNIFF_BYTES + 10];
        v[SNIFF_BYTES + 5] = 0;
        assert!(!looks_binary(&v));
    }

    #[test]
    fn missing_root_is_an_error() {
        let opts = WalkOptions {
            root: PathBuf::from("/definitely/not/here"),
            ..WalkOptions::default()
        };
        assert!(matches!(
            collect(&opts, &crate::tokens::Heuristic),
            Err(Error::NotADirectory(_))
        ));
    }
}

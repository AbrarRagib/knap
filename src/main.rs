//! `ctxpack` command-line interface.

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};

use ctxpack::render::{self, Format};
use ctxpack::{pack, tokens, walk, CharRatio, Heuristic, Packed, SkipReason, WalkOptions};

/// Output format, mirrored from the library so `clap` derives stay out of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliFormat {
    /// Fenced code blocks under headings.
    Md,
    /// One `<file>` element per file.
    Xml,
    /// Machine-readable output.
    Json,
}

impl From<CliFormat> for Format {
    fn from(f: CliFormat) -> Self {
        match f {
            CliFormat::Md => Self::Markdown,
            CliFormat::Xml => Self::Xml,
            CliFormat::Json => Self::Json,
        }
    }
}

/// Pack a repository into an LLM context window, under a hard token budget.
///
/// A CLI flags struct is the one place a pile of bools is the correct shape:
/// each maps to exactly one user-facing switch.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(name = "ctxpack", version, about, long_about = None)]
struct Cli {
    /// Directory to pack.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Token budget. Use 0 for unlimited.
    #[arg(short, long, default_value_t = 100_000, value_name = "N")]
    budget: usize,

    /// Output format.
    #[arg(short, long, value_enum, default_value_t = CliFormat::Md)]
    format: CliFormat,

    /// Write to a file instead of stdout.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,

    /// Only include paths matching this glob. Repeatable.
    #[arg(short = 'i', long, value_name = "GLOB")]
    include: Vec<String>,

    /// Exclude paths matching this glob. Repeatable.
    #[arg(short = 'e', long, value_name = "GLOB")]
    exclude: Vec<String>,

    /// Always include paths matching this glob, whatever they rank. Repeatable.
    #[arg(short = 'p', long, value_name = "GLOB")]
    pin: Vec<String>,

    /// Skip files larger than this many bytes.
    #[arg(long, default_value_t = walk::DEFAULT_MAX_FILE_BYTES, value_name = "BYTES")]
    max_file_size: u64,

    /// Include dotfiles.
    #[arg(long)]
    hidden: bool,

    /// Ignore .gitignore and friends.
    #[arg(long)]
    no_ignore: bool,

    /// Follow symbolic links.
    #[arg(long)]
    follow_links: bool,

    /// Estimate tokens at a fixed characters-per-token ratio instead of the
    /// built-in heuristic.
    #[arg(long, value_name = "CHARS")]
    token_ratio: Option<f64>,

    /// List what would be packed, without the contents.
    #[arg(short, long)]
    list: bool,

    /// Print a summary to stderr.
    #[arg(short, long)]
    stats: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let started = Instant::now();

    let opts = WalkOptions {
        root: cli.path.clone(),
        include: cli.include.clone(),
        exclude: cli.exclude.clone(),
        pin: cli.pin.clone(),
        hidden: cli.hidden,
        respect_ignore: !cli.no_ignore,
        follow_links: cli.follow_links,
        max_file_bytes: cli.max_file_size,
    };

    let budget = if cli.budget == 0 {
        usize::MAX
    } else {
        cli.budget
    };

    let (files, walk_skips) = match cli.token_ratio {
        Some(chars_per_token) => walk::collect(&opts, &CharRatio { chars_per_token }),
        None => walk::collect(&opts, &Heuristic),
    }
    .with_context(|| format!("failed to read {}", cli.path.display()))?;

    let packed = pack::with_walk_skips(pack::pack(files, budget), walk_skips);

    if cli.list {
        list(&packed)?;
    } else {
        emit(&cli, &packed)?;
    }

    if cli.stats {
        stats(&packed, started.elapsed().as_secs_f64())?;
    }
    Ok(())
}

fn emit(cli: &Cli, packed: &Packed) -> Result<()> {
    match &cli.output {
        Some(path) => {
            let file = std::fs::File::create(path)
                .with_context(|| format!("failed to create {}", path.display()))?;
            let mut w = BufWriter::new(file);
            render::render(packed, &cli.path, cli.format.into(), &mut w)?;
            w.flush()?;
        }
        None => {
            let stdout = io::stdout();
            let mut w = BufWriter::new(stdout.lock());
            render::render(packed, &cli.path, cli.format.into(), &mut w)?;
            w.flush()?;
        }
    }
    Ok(())
}

fn list(packed: &Packed) -> Result<()> {
    let stdout = io::stdout();
    let mut w = BufWriter::new(stdout.lock());
    for f in &packed.files {
        writeln!(
            w,
            "{:>9}  {}{}",
            f.tokens,
            f.rel.display(),
            if f.pinned { "  (pinned)" } else { "" }
        )?;
    }
    w.flush()?;
    Ok(())
}

fn stats(packed: &Packed, seconds: f64) -> Result<()> {
    let mut e = io::stderr().lock();
    writeln!(e)?;
    writeln!(
        e,
        "packed  {} files, ~{} tokens ({:.0}% of budget)",
        packed.files.len(),
        packed.tokens,
        packed.utilisation() * 100.0
    )?;

    let mut binary = 0;
    let mut large = 0;
    let mut other = 0;
    for s in &packed.skipped {
        match s.reason {
            SkipReason::Binary | SkipReason::NotUtf8 => binary += 1,
            SkipReason::TooLarge => large += 1,
            SkipReason::OverBudget => {}
            SkipReason::Unreadable => other += 1,
        }
    }
    writeln!(
        e,
        "skipped {} over budget, {} binary, {} oversized, {} unreadable",
        packed.dropped_for_budget(),
        binary,
        large,
        other
    )?;
    writeln!(e, "took    {seconds:.3}s")?;

    // The single most useful line: what you are about to lose.
    let mut dropped: Vec<_> = packed
        .skipped
        .iter()
        .filter(|s| s.reason == SkipReason::OverBudget)
        .collect();
    dropped.sort_by(|a, b| b.tokens.cmp(&a.tokens));
    if !dropped.is_empty() {
        writeln!(e, "\nlargest files left out:")?;
        for s in dropped.iter().take(5) {
            writeln!(e, "  {:>9}  {}", s.tokens, s.rel.display())?;
        }
    }
    Ok(())
}

/// Keeps the `tokens` import honest when features change.
#[allow(dead_code)]
fn _assert_counter_object_safe(c: &dyn tokens::TokenCounter) -> usize {
    c.count("")
}

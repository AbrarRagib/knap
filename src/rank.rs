//! Relevance scoring.
//!
//! Every candidate file gets a *weight* (how much a reader would want it) and a
//! *value* (weight scaled sublinearly by size). [`crate::pack`] then fills the
//! budget by value density, so a small high-signal file beats a large low-signal
//! one without tiny files crowding out everything else.
//!
//! The scoring is pure, total, and deterministic: same path in, same number out.

use std::path::Path;

/// Weight applied to a file whose extension we do not recognise.
const UNKNOWN_EXT: f64 = 0.30;

/// How steeply relevance decays with directory depth.
const DEPTH_DECAY: f64 = 0.12;

/// How value scales with file size.
///
/// Value is `weight * tokens^SIZE_EXPONENT`, so density (value per token) is
/// `weight / tokens^(1 - SIZE_EXPONENT)`. The exponent is the whole ballgame:
///
/// - At `1.0`, density collapses to `weight` and size stops mattering; one huge
///   file can swallow the budget.
/// - At `0.5`, density is `weight / sqrt(tokens)`, which sounds reasonable and
///   is badly wrong. A 12-token build artifact scores ~0.087 while a
///   5,000-token source file scores ~0.013 — junk wins by 7x purely for being
///   small. This was a real bug, caught by running the tool on its own repo.
/// - At `0.9`, density is `weight / tokens^0.1`: relevance dominates, and size
///   is only a tiebreak between files of similar worth. That is what we want.
pub const SIZE_EXPONENT: f64 = 0.9;

/// Base weight by file extension.
fn extension_weight(ext: &str) -> f64 {
    match ext {
        // Source code: the whole point of the tool.
        "rs" | "go" | "py" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "java" | "kt" | "kts" | "c"
        | "h" | "cc" | "cpp" | "hpp" | "cs" | "rb" | "php" | "swift" | "scala" | "ex" | "exs"
        | "zig" | "lua" | "sh" | "bash" | "sql" | "proto" => 1.0,
        // Prose that usually explains the code.
        "md" | "mdx" | "rst" | "adoc" | "txt" => 0.70,
        // Configuration: useful, rarely the answer.
        "toml" | "json" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" => 0.55,
        // Markup and styling.
        "html" | "css" | "scss" | "sass" | "less" | "vue" | "svelte" => 0.50,
        // Machine-generated noise.
        "lock" | "snap" | "min" | "map" | "csv" | "tsv" | "svg" => 0.03,
        _ => UNKNOWN_EXT,
    }
}

/// Multiplier for files whose *name* carries meaning regardless of extension.
fn filename_multiplier(name: &str) -> f64 {
    if name.starts_with("readme") {
        return 3.0;
    }
    match name {
        "cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "poetry.lock"
        | "go.sum" | "gemfile.lock" | "composer.lock" => 0.02,
        "cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "pom.xml"
        | "build.gradle" | "makefile" | "dockerfile" | "cmakelists.txt" => 2.0,
        "main.rs" | "lib.rs" | "main.go" | "main.py" | "__init__.py" | "index.ts" | "index.js"
        | "app.ts" | "app.py" => 1.4,
        "mod.rs" | "types.rs" | "types.ts" => 1.2,
        _ => 1.0,
    }
}

/// Multiplier derived from the directories a file sits under.
fn directory_multiplier(rel: &Path) -> f64 {
    let mut m = 1.0f64;
    let last = rel.components().count().saturating_sub(1);

    for (i, part) in rel.components().enumerate() {
        if i == last {
            break; // the file name itself is handled elsewhere
        }
        let Some(seg) = part.as_os_str().to_str() else {
            continue;
        };
        let seg = seg.to_ascii_lowercase();
        m *= match seg.as_str() {
            "node_modules" | "vendor" | "third_party" | "target" | "dist" | "build" | ".git"
            | "__pycache__" | ".venv" | "venv" => 0.03,
            "test" | "tests" | "__tests__" | "spec" | "specs" | "testdata" | "fixtures" => 0.45,
            "examples" | "example" | "docs" | "doc" | "benches" | "bench" => 0.60,
            "generated" | "gen" | "migrations" => 0.35,
            _ => 1.0,
        };
    }
    m
}

/// Whether the file name itself marks it as a test.
///
/// Handles both `foo_test.rs` and `foo.test.ts` by stripping the final
/// extension first. `name` is already lowercased by the caller, so plain
/// suffix matching is correct here.
fn test_name_multiplier(name: &str) -> f64 {
    const TEST_SUFFIXES: [&str; 4] = ["_test", ".test", "_spec", ".spec"];

    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    if stem.starts_with("test_") || TEST_SUFFIXES.iter().any(|s| stem.ends_with(s)) {
        0.45
    } else {
        1.0
    }
}

/// Relevance weight of `rel`, a path relative to the repository root.
///
/// Higher is more interesting. The scale is arbitrary but stable; only the
/// ordering matters.
///
/// ```
/// use std::path::Path;
/// use ctxpack::rank::weight;
///
/// assert!(weight(Path::new("README.md")) > weight(Path::new("Cargo.lock")));
/// assert!(weight(Path::new("src/lib.rs")) > weight(Path::new("tests/big.rs")));
/// ```
#[must_use]
pub fn weight(rel: &Path) -> f64 {
    let name = rel
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let ext = rel
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let depth = rel.components().count().saturating_sub(1) as f64;

    extension_weight(&ext)
        * filename_multiplier(&name)
        * test_name_multiplier(&name)
        * directory_multiplier(rel)
        / (1.0 + DEPTH_DECAY * depth)
}

/// Value of including `rel` given that it costs `tokens` tokens.
///
/// Value grows sublinearly with size: a file twice as long is worth more, but
/// not twice as much. See [`SIZE_EXPONENT`] for why the curve is shaped the way
/// it is.
#[must_use]
pub fn value(rel: &Path, tokens: usize) -> f64 {
    weight(rel) * (tokens as f64).powf(SIZE_EXPONENT)
}

/// Value per token. This is the quantity [`crate::pack`] sorts on.
#[must_use]
pub fn density(rel: &Path, tokens: usize) -> f64 {
    if tokens == 0 {
        return 0.0;
    }
    value(rel, tokens) / tokens as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn p(s: &str) -> &Path {
        Path::new(s)
    }

    #[test]
    fn readme_outranks_lockfile() {
        assert!(weight(p("README.md")) > weight(p("Cargo.lock")));
    }

    #[test]
    fn source_outranks_vendored_source() {
        assert!(weight(p("src/main.rs")) > weight(p("vendor/foo/main.rs")));
    }

    #[test]
    fn tests_rank_below_implementation() {
        assert!(weight(p("src/pack.rs")) > weight(p("tests/pack.rs")));
        assert!(weight(p("src/pack.rs")) > weight(p("src/pack_test.rs")));
    }

    #[test]
    fn shallow_outranks_deep() {
        assert!(weight(p("src/a.rs")) > weight(p("src/a/b/c/d/a.rs")));
    }

    #[test]
    fn unknown_extension_still_scores() {
        assert!(weight(p("Justfile")) > 0.0);
    }

    #[test]
    fn scoring_is_deterministic() {
        assert!((weight(p("src/lib.rs")) - weight(p("src/lib.rs"))).abs() < f64::EPSILON);
    }

    #[test]
    fn value_grows_sublinearly() {
        let small = value(p("src/a.rs"), 100);
        let big = value(p("src/a.rs"), 400);
        assert!(big > small);
        assert!(big < small * 4.0);
    }

    #[test]
    fn density_prefers_small_files_of_equal_weight() {
        assert!(density(p("src/a.rs"), 100) > density(p("src/b.rs"), 10_000));
    }

    #[test]
    fn tiny_junk_does_not_outrank_real_source() {
        // Regression. Found by running ctxpack on its own repository: with a
        // sqrt size discount, a 12-token build artifact beat a 5,000-token
        // source file on density and got packed instead of it.
        assert!(density(p("src/render.rs"), 5_000) > density(p("CACHEDIR.TAG"), 12));
    }

    #[test]
    fn relevance_beats_size_across_two_orders_of_magnitude() {
        // A big README still outranks a small lockfile.
        assert!(density(p("README.md"), 8_000) > density(p("Cargo.lock"), 50));
    }

    #[test]
    fn empty_file_has_zero_density() {
        assert!(density(p("src/a.rs"), 0).abs() < f64::EPSILON);
    }
}

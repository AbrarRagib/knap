//! Fitting files into a token budget.
//!
//! This is a bounded knapsack problem, and the exact solution is not worth it:
//! the "values" are heuristic to begin with, so an optimal fill of an
//! approximate objective buys nothing. `ctxpack` uses the classic greedy
//! density-first fill, which is within a constant factor of optimal and runs in
//! `O(n log n)`.
//!
//! Three deliberate choices:
//!
//! - Pinned files are placed first, in path order, before anything competes.
//!   Note that a pin buys *priority*, not exemption: the budget is a hard
//!   ceiling, and a pinned file that cannot fit is reported as
//!   [`SkipReason::OverBudget`] like any other. A tool that quietly blew past
//!   the number you gave it would be worse than useless.
//! - When a file does not fit, the fill **continues** rather than stopping, so a
//!   single large file cannot strand the tail of the budget.
//! - Output is sorted by path, not by rank, so diffs between two runs are
//!   readable.

use std::cmp::Ordering;

use crate::walk::{Skip, SkipReason, SourceFile};

/// The result of fitting files into a budget.
#[derive(Debug, Clone)]
pub struct Packed {
    /// Selected files, sorted by relative path.
    pub files: Vec<SourceFile>,
    /// Everything rejected, by the walk or by the budget.
    pub skipped: Vec<Skip>,
    /// Total token cost of [`Packed::files`].
    pub tokens: usize,
    /// The budget this pack was fitted to.
    pub budget: usize,
    /// How many files were offered to [`pack`].
    pub considered: usize,
}

impl Packed {
    /// Budget utilisation in the range `0.0..=1.0`.
    #[must_use]
    pub fn utilisation(&self) -> f64 {
        if self.budget == 0 {
            return 0.0;
        }
        (self.tokens as f64 / self.budget as f64).min(1.0)
    }

    /// Files dropped specifically because the budget ran out.
    #[must_use]
    pub fn dropped_for_budget(&self) -> usize {
        self.skipped
            .iter()
            .filter(|s| s.reason == SkipReason::OverBudget)
            .count()
    }
}

/// Order by density, descending; ties broken by path so output is stable.
fn by_density(a: &SourceFile, b: &SourceFile) -> Ordering {
    b.density()
        .partial_cmp(&a.density())
        .unwrap_or(Ordering::Equal)
        .then_with(|| a.rel.cmp(&b.rel))
}

/// Fit `files` into `budget` tokens.
///
/// Pass `usize::MAX` for an unlimited budget. Empty files are always included:
/// they cost nothing, and their absence would be more confusing than their
/// presence.
///
/// The output is deterministic for a given input set and budget.
#[must_use]
pub fn pack(files: Vec<SourceFile>, budget: usize) -> Packed {
    let considered = files.len();
    let mut selected: Vec<SourceFile> = Vec::new();
    let mut skipped: Vec<Skip> = Vec::new();
    let mut used: usize = 0;

    let (mut pinned, mut rest): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.pinned);

    pinned.sort_by(|a, b| a.rel.cmp(&b.rel));
    rest.sort_by(by_density);

    for f in pinned.into_iter().chain(rest) {
        if used.saturating_add(f.tokens) <= budget {
            used += f.tokens;
            selected.push(f);
        } else {
            skipped.push(Skip {
                rel: f.rel,
                reason: SkipReason::OverBudget,
                tokens: f.tokens,
            });
        }
    }

    selected.sort_by(|a, b| a.rel.cmp(&b.rel));
    skipped.sort_by(|a, b| a.rel.cmp(&b.rel));

    Packed {
        files: selected,
        skipped,
        tokens: used,
        budget,
        considered,
    }
}

/// Merge walk-time skips into a [`Packed`], keeping the skip list sorted.
#[must_use]
pub fn with_walk_skips(mut packed: Packed, walk_skips: Vec<Skip>) -> Packed {
    packed.skipped.extend(walk_skips);
    packed.skipped.sort_by(|a, b| a.rel.cmp(&b.rel));
    packed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn file(rel: &str, tokens: usize, value: f64, pinned: bool) -> SourceFile {
        SourceFile {
            path: PathBuf::from(rel),
            rel: PathBuf::from(rel),
            bytes: tokens * 4,
            contents: "x".repeat(tokens),
            tokens,
            value,
            pinned,
        }
    }

    #[test]
    fn everything_fits_when_budget_is_generous() {
        let files = vec![file("a.rs", 10, 1.0, false), file("b.rs", 20, 1.0, false)];
        let p = pack(files, 1000);
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.tokens, 30);
        assert!(p.skipped.is_empty());
    }

    #[test]
    fn budget_is_never_exceeded() {
        let files = vec![
            file("a.rs", 60, 100.0, false),
            file("b.rs", 60, 100.0, false),
            file("c.rs", 60, 100.0, false),
        ];
        let p = pack(files, 100);
        assert!(p.tokens <= 100);
    }

    #[test]
    fn denser_files_win() {
        // Same token cost, different value.
        let files = vec![
            file("cheap.rs", 50, 1.0, false),
            file("rich.rs", 50, 99.0, false),
        ];
        let p = pack(files, 50);
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.files[0].rel, PathBuf::from("rich.rs"));
    }

    #[test]
    fn pinned_files_beat_denser_rivals() {
        let files = vec![
            file("pinned.txt", 50, 0.001, true),
            file("dense.rs", 50, 999.0, false),
        ];
        let p = pack(files, 50);
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.files[0].rel, PathBuf::from("pinned.txt"));
    }

    #[test]
    fn a_giant_file_does_not_strand_the_tail() {
        // The whale is densest but does not fit; smaller files must still land.
        let files = vec![
            file("whale.rs", 1000, 100_000.0, false),
            file("minnow_a.rs", 5, 1.0, false),
            file("minnow_b.rs", 5, 1.0, false),
        ];
        let p = pack(files, 20);
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.tokens, 10);
        assert_eq!(p.dropped_for_budget(), 1);
    }

    #[test]
    fn empty_files_are_free_and_kept() {
        let files = vec![file("empty.rs", 0, 0.0, false)];
        let p = pack(files, 0);
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.tokens, 0);
    }

    #[test]
    fn zero_budget_admits_nothing_that_costs() {
        let p = pack(vec![file("a.rs", 1, 1.0, false)], 0);
        assert!(p.files.is_empty());
        assert_eq!(p.dropped_for_budget(), 1);
    }

    #[test]
    fn output_is_sorted_by_path_not_by_density() {
        let files = vec![
            file("z.rs", 10, 100.0, false),
            file("a.rs", 10, 1.0, false),
            file("m.rs", 10, 50.0, false),
        ];
        let p = pack(files, 1000);
        let names: Vec<_> = p.files.iter().map(|f| f.rel.to_str().unwrap()).collect();
        assert_eq!(names, vec!["a.rs", "m.rs", "z.rs"]);
    }

    #[test]
    fn packing_is_deterministic_under_ties() {
        let mk = || {
            vec![
                file("b.rs", 10, 5.0, false),
                file("a.rs", 10, 5.0, false),
                file("c.rs", 10, 5.0, false),
            ]
        };
        let first = pack(mk(), 20);
        let second = pack(mk(), 20);
        let names = |p: &Packed| -> Vec<String> {
            p.files
                .iter()
                .map(|f| f.rel.display().to_string())
                .collect()
        };
        assert_eq!(names(&first), names(&second));
        // Ties break on path, so a.rs and b.rs win over c.rs.
        assert_eq!(names(&first), vec!["a.rs".to_string(), "b.rs".to_string()]);
    }

    #[test]
    fn utilisation_is_reported() {
        let p = pack(vec![file("a.rs", 50, 1.0, false)], 100);
        assert!((p.utilisation() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn utilisation_of_zero_budget_is_zero() {
        let p = pack(vec![], 0);
        assert!(p.utilisation().abs() < f64::EPSILON);
    }

    #[test]
    fn unlimited_budget_takes_everything() {
        let files = vec![file("a.rs", 1_000_000, 1.0, false)];
        let p = pack(files, usize::MAX);
        assert_eq!(p.files.len(), 1);
    }
}

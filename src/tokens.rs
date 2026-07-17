//! Token estimation.
//!
//! `ctxpack` deliberately ships without a real BPE tokenizer: vocabulary files
//! are large, model-specific, and go stale. Instead it exposes a
//! [`TokenCounter`] trait with two cheap, dependency-free implementations, and
//! lets callers plug in a real tokenizer when exactness matters.
//!
//! [`Heuristic`] is the default. It approximates GPT/Claude-style byte-pair
//! encoding by scoring runs of characters rather than whole words, which keeps
//! it honest on source code where punctuation density is high and the naive
//! "four characters per token" rule underestimates badly.

/// Estimates how many tokens a string will occupy in a model's context window.
pub trait TokenCounter: Sync {
    /// Returns the estimated token count for `text`.
    fn count(&self, text: &str) -> usize;
}

/// Character classes that BPE tends to segment along.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// ASCII letters and `_`.
    Word,
    /// ASCII digits.
    Digit,
    /// Spaces and tabs.
    Space,
    /// Line breaks.
    Newline,
    /// Punctuation, symbols, and any non-ASCII scalar.
    Other,
}

fn classify(c: char) -> Kind {
    match c {
        '\n' => Kind::Newline,
        ' ' | '\t' | '\r' => Kind::Space,
        c if c.is_ascii_digit() => Kind::Digit,
        c if c.is_ascii_alphabetic() || c == '_' => Kind::Word,
        _ => Kind::Other,
    }
}

/// Cost of a run of `len` characters of a single class.
fn run_cost(kind: Kind, len: usize) -> usize {
    match kind {
        // Common words are one token; longer identifiers split roughly every
        // four characters.
        Kind::Word => len.div_ceil(4).max(1),
        // Digits are chunked more aggressively than letters.
        Kind::Digit => len.div_ceil(3).max(1),
        // A single space merges into the following word and is free.
        // Indentation is not free.
        Kind::Space => {
            if len == 1 {
                0
            } else {
                len.div_ceil(4)
            }
        }
        // Line breaks are their own token; punctuation and non-ASCII scalars
        // rarely merge into anything. Both cost one per character.
        Kind::Newline | Kind::Other => len,
    }
}

/// The default estimator: a run-length approximation of byte-pair encoding.
///
/// This is an **estimate**, not ground truth. It is calibrated so that English
/// prose lands near four characters per token and source code lands meaningfully
/// denser (both properties are asserted in the tests), which is the behaviour
/// real BPE vocabularies exhibit. It does not reproduce any specific
/// vocabulary's output, and it never will — that is the price of not shipping a
/// megabyte of merge rules that goes stale on the next model release.
///
/// Leave headroom on your budget. If you need exactness, implement
/// [`TokenCounter`] over a real tokenizer and hand it to
/// [`crate::run_with`].
///
/// ```
/// use ctxpack::tokens::{Heuristic, TokenCounter};
///
/// let n = Heuristic.count("fn main() {}");
/// assert!(n > 0);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Heuristic;

impl TokenCounter for Heuristic {
    fn count(&self, text: &str) -> usize {
        let mut total = 0usize;
        let mut run: Option<(Kind, usize)> = None;

        for c in text.chars() {
            let k = classify(c);
            match run {
                Some((prev, len)) if prev == k => run = Some((prev, len + 1)),
                Some((prev, len)) => {
                    total += run_cost(prev, len);
                    run = Some((k, 1));
                }
                None => run = Some((k, 1)),
            }
        }
        if let Some((kind, len)) = run {
            total += run_cost(kind, len);
        }
        total
    }
}

/// A fixed characters-per-token estimator, for callers who want the classic
/// "divide by four" behaviour or have measured their own ratio.
#[derive(Debug, Clone, Copy)]
pub struct CharRatio {
    /// Characters per token. Must be greater than zero.
    pub chars_per_token: f64,
}

impl Default for CharRatio {
    fn default() -> Self {
        Self {
            chars_per_token: 4.0,
        }
    }
}

impl TokenCounter for CharRatio {
    fn count(&self, text: &str) -> usize {
        let ratio = if self.chars_per_token > 0.0 {
            self.chars_per_token
        } else {
            4.0
        };
        (text.chars().count() as f64 / ratio).ceil() as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_string_costs_nothing() {
        assert_eq!(Heuristic.count(""), 0);
        assert_eq!(CharRatio::default().count(""), 0);
    }

    #[test]
    fn short_word_is_one_token() {
        assert_eq!(Heuristic.count("the"), 1);
        assert_eq!(Heuristic.count("cat"), 1);
    }

    #[test]
    fn single_space_is_free() {
        // "the cat" should not cost more than "the" + "cat".
        assert_eq!(Heuristic.count("the cat"), 2);
    }

    #[test]
    fn indentation_is_not_free() {
        assert!(Heuristic.count("        x") > Heuristic.count(" x"));
    }

    #[test]
    fn counting_is_monotonic() {
        let a = "let x = 1;";
        let b = "let x = 1; let y = 2;";
        assert!(Heuristic.count(b) > Heuristic.count(a));
    }

    #[test]
    fn prose_lands_near_four_chars_per_token() {
        let prose = "The quick brown fox jumps over the lazy dog. \
             Pack my box with five dozen liquor jugs. \
             How vexingly quick daft zebras jump.";
        let tokens = Heuristic.count(prose);
        let ratio = prose.chars().count() as f64 / tokens as f64;
        assert!(
            (3.0..=5.5).contains(&ratio),
            "prose ratio was {ratio}, expected 3.0..=5.5"
        );
    }

    #[test]
    fn code_is_denser_than_prose() {
        let code = "fn main() { let v: Vec<u32> = (0..10).map(|i| i * 2).collect(); }";
        let tokens = Heuristic.count(code);
        let ratio = code.chars().count() as f64 / tokens as f64;
        assert!(
            ratio < 4.0,
            "code ratio was {ratio}, expected under 4.0 chars/token"
        );
    }

    #[test]
    fn char_ratio_respects_configuration() {
        let c = CharRatio {
            chars_per_token: 2.0,
        };
        assert_eq!(c.count("abcd"), 2);
    }

    #[test]
    fn char_ratio_rejects_nonsense_ratio() {
        let c = CharRatio {
            chars_per_token: 0.0,
        };
        assert_eq!(c.count("abcd"), 1);
    }
}

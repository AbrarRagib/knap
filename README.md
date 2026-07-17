# ctxpack

**Pack a repository into an LLM context window, under a hard token budget.**

[![CI](https://github.com/OWNER/ctxpack/actions/workflows/ci.yml/badge.svg)](https://github.com/OWNER/ctxpack/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/ctxpack.svg)](https://crates.io/crates/ctxpack)
[![docs.rs](https://img.shields.io/docsrs/ctxpack)](https://docs.rs/ctxpack)
[![MSRV](https://img.shields.io/badge/rustc-1.75+-blue.svg)](#msrv)

You want to paste a codebase into a model. The codebase is 400k tokens. The
window is 200k. So you start deleting things by hand, and you delete the wrong
things.

`ctxpack` does it for you, and it never goes over.

```console
$ ctxpack . --budget 200000 --output context.md --stats

packed  236 files, ~199999 tokens (100% of budget)
skipped 5803 over budget, 28 binary, 0 oversized, 0 unreadable
took    0.432s

largest files left out:
     168452  regex-syntax-0.8.11/src/unicode_tables/property_bool.rs
     119494  zerocopy-0.8.54/src/lib.rs
     104930  regex-syntax-0.8.11/src/unicode_tables/general_category.rs
      88585  regex-syntax-0.8.11/src/ast/parse.rs
      85568  syn-2.0.119/tests/debug/gen.rs
```

That is a real run against 6,370 files of Rust source. Note what it chose to
throw away first: a 168k-token generated Unicode table. Note also that it told
you.

Single binary. No runtime, no config file, no network. The output is
byte-for-byte reproducible.

---

## Why not just `cat **/*.rs`?

Because you blow the budget on the wrong files. `ctxpack` ranks every file
before it packs, so when the budget bites, the lockfile goes and your source
stays.

Run it on this very repository with a budget too small to fit everything:

```console
$ ctxpack . --budget 12000 --list --stats
      561  Cargo.toml
       45  LICENSE-APACHE
     3305  README.md
     1060  benches/pack.rs
        8  rustfmt.toml
      553  src/error.rs
     1053  src/lib.rs
     2633  src/main.rs
     2626  src/tokens.rs

packed  9 files, ~11844 tokens (99% of budget)
skipped 7 over budget, 0 binary, 0 oversized, 0 unreadable

largest files left out:
       9779  Cargo.lock
       5637  src/render.rs
       4556  src/walk.rs
```

99% of the budget used. The 9,779 tokens of lockfile noise were the first thing
dropped, and `README.md` — the single most explanatory file in the repo — was
kept. That is the entire product.

## Install

```sh
cargo install ctxpack
```

Or build from source:

```sh
git clone https://github.com/OWNER/ctxpack && cd ctxpack
cargo build --release   # ./target/release/ctxpack
```

## Usage

```
ctxpack [PATH] [OPTIONS]

  -b, --budget <N>         Token budget; 0 means unlimited  [default: 100000]
  -f, --format <FORMAT>    md | xml | json                  [default: md]
  -o, --output <FILE>      Write to a file instead of stdout
  -i, --include <GLOB>     Only include matching paths (repeatable)
  -e, --exclude <GLOB>     Exclude matching paths (repeatable)
  -p, --pin <GLOB>         Always include, whatever it ranks (repeatable)
  -l, --list               List what would be packed, without contents
  -s, --stats              Print a summary to stderr
      --max-file-size <N>  Skip files over N bytes           [default: 1048576]
      --hidden             Include dotfiles
      --no-ignore          Ignore .gitignore and friends
      --token-ratio <N>    Use a fixed chars-per-token estimate instead
```

Some things people actually do:

```sh
# Just the Rust, minus the tests, as XML for Claude.
ctxpack . -i '*.rs' -e 'tests/*' -f xml -o context.xml

# The lockfile is 25% of my context and worth nothing.
ctxpack . -e Cargo.lock

# Keep the architecture doc no matter what it ranks.
ctxpack . -b 50000 -p 'docs/ARCHITECTURE.md'

# What would I lose at half the budget?
ctxpack . -b 50000 --list --stats

# Feed it to something else.
ctxpack . -f json | jq '.files[] | {path, tokens}'
```

A glob with no `/` matches at any depth, so `-i '*.rs'` means what you think it
means. A glob with a `/` is anchored to the repository root.

## How it works

Four stages, each usable as a library:

| Stage | What it does |
|---|---|
| [`walk`] | Traverse the tree, honour `.gitignore`, drop binaries, read and token-count survivors in parallel |
| [`rank`] | Score each file's relevance from its path alone |
| [`pack`] | Greedily fill the budget by value density |
| [`render`] | Emit Markdown, XML, or JSON |

### Ranking

Every file gets a weight from its path: extension (`.rs` beats `.yaml` beats
`.lock`), filename (`README.md` gets a 3x boost, `Cargo.lock` a 50x penalty),
directory (`vendor/` and `target/` are near-zero, `tests/` is discounted), and
depth.

Value is `weight × tokens^0.9`, so density (value per token) is
`weight / tokens^0.1`. That exponent is load-bearing, and getting it wrong is
easy — see [`SIZE_EXPONENT`](src/rank.rs) for the bug that shipped at `0.5` and
what it did.

### Packing

Bounded knapsack, solved greedily by density. Exact solutions are pointless
here: the values are heuristic to begin with, so an optimal fill of an
approximate objective buys nothing but runtime.

Three guarantees:

- **The budget is hard.** Nothing crosses it. Not even a `--pin` — a pin buys
  priority, not exemption, and a pin that cannot fit is reported rather than
  smuggled in.
- **A large file cannot strand the tail.** When something does not fit, the fill
  continues instead of stopping.
- **Output is deterministic.** Sorted by path, ties broken by path. Two runs
  produce identical bytes, so diffing two packs tells you something.

### Token counting

`ctxpack` ships no BPE vocabulary. Merge tables are large, model-specific, and
stale the moment a new model lands. Instead it estimates by scoring runs of
characters — words, digit groups, indentation, punctuation — which is what
actually drives BPE's behaviour on source code, where the naive "4 chars per
token" rule underestimates badly.

It is an estimate. Leave headroom. If you need exactness, implement
`TokenCounter` over a real tokenizer:

```rust
use ctxpack::{run_with, Options, TokenCounter};

struct Tiktoken(tiktoken_rs::CoreBPE);

impl TokenCounter for Tiktoken {
    fn count(&self, text: &str) -> usize {
        self.0.encode_ordinary(text).len()
    }
}

let packed = run_with(&Options::for_root("."), &Tiktoken(bpe))?;
```

## Performance

Measured on the Rust crate registry source tree — 6,370 files, 99 MB, packed to
a 200k budget:

| | Time |
|---|---|
| warm page cache (median of 5) | **0.44s** |
| cold page cache (first run after boot) | **10.1s** |

The cold number is the honest one to look at, and it is entirely disk: 99 MB off
a throttled container filesystem at roughly 10 MB/s. Once the tree is in cache,
the actual work — walking, reading, token-counting 6,370 files — takes under half
a second.

Both numbers come from a **single-vCPU** container, so the Rayon pool had exactly
one thread and the parallel read path contributed nothing at all. On any real
machine this is a floor, not a ceiling. Reproduce it yourself:

```sh
cargo build --release
./target/release/ctxpack ~/.cargo/registry/src -b 200000 --no-ignore --stats -o /dev/null
```

No comparison table against other tools, because I have not run them under
conditions fair enough to publish. If you do, open an issue.

## Library

```rust
use ctxpack::{render, run, Format, Options};

let packed = run(&Options {
    budget: 50_000,
    ..Options::for_root(".")
})?;

println!("{} files, {} tokens", packed.files.len(), packed.tokens);
print!("{}", render::to_string(&packed, ".".as_ref(), Format::Markdown)?);
```

Full docs at [docs.rs/ctxpack](https://docs.rs/ctxpack).

## MSRV

Rust **1.75**, enforced in CI. The committed `Cargo.lock` is what pins the
dependency tree to versions that still build there; CI checks with `--locked`.

## Testing

72 tests: 49 unit, 19 integration against real temp directories, 4 doctests.
CI additionally runs `clippy` at `pedantic` with `-D warnings`, checks
formatting, builds docs with `-D warnings`, tests on Linux/macOS/Windows, and
dogfoods — if `ctxpack` cannot pack its own repository, it does not ship.

```sh
cargo test          # everything
cargo bench         # criterion benchmarks for the two hot paths
```

The ranking bug above was found by dogfooding, not by review. It is now a
regression test.

## License

MIT or Apache-2.0, at your option.

[`walk`]: src/walk.rs
[`rank`]: src/rank.rs
[`pack`]: src/pack.rs
[`render`]: src/render.rs

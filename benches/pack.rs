//! Benchmarks for the two hot paths: token counting and budget packing.
//!
//! Run with `cargo bench`.

// `criterion_group!` expands to an undocumented public function, and the
// crate lints deny missing docs. Benchmarks are not public API.
#![allow(missing_docs)]

use std::path::PathBuf;

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use ctxpack::pack::pack;
use ctxpack::tokens::{CharRatio, Heuristic, TokenCounter};
use ctxpack::walk::SourceFile;

/// A plausible chunk of source code, repeated to the requested size.
fn source_of(bytes: usize) -> String {
    const UNIT: &str = r"
pub fn checked_add(a: u32, b: u32) -> Option<u32> {
    let (sum, overflowed) = a.overflowing_add(b);
    if overflowed { None } else { Some(sum) }
}
";
    UNIT.repeat(bytes / UNIT.len() + 1)
}

fn synthetic_files(n: usize) -> Vec<SourceFile> {
    (0..n)
        .map(|i| {
            let rel = PathBuf::from(format!("src/module_{}/file_{i}.rs", i % 32));
            let contents = source_of(200 + (i % 40) * 100);
            let tokens = Heuristic.count(&contents);
            let value = ctxpack::rank::value(&rel, tokens);
            SourceFile {
                path: rel.clone(),
                rel,
                bytes: contents.len(),
                contents,
                tokens,
                value,
                pinned: i % 100 == 0,
            }
        })
        .collect()
}

fn bench_tokens(c: &mut Criterion) {
    let mut group = c.benchmark_group("tokens");
    for size in [1_024usize, 64 * 1_024, 1_024 * 1_024] {
        let text = source_of(size);
        group.throughput(Throughput::Bytes(text.len() as u64));
        group.bench_with_input(BenchmarkId::new("heuristic", size), &text, |b, t| {
            b.iter(|| black_box(Heuristic.count(black_box(t))));
        });
        group.bench_with_input(BenchmarkId::new("char_ratio", size), &text, |b, t| {
            b.iter(|| black_box(CharRatio::default().count(black_box(t))));
        });
    }
    group.finish();
}

fn bench_pack(c: &mut Criterion) {
    let mut group = c.benchmark_group("pack");
    for n in [100usize, 1_000, 10_000] {
        let files = synthetic_files(n);
        group.throughput(Throughput::Elements(n as u64));
        group.bench_with_input(BenchmarkId::new("greedy", n), &files, |b, files| {
            b.iter_batched(
                || files.clone(),
                |files| black_box(pack(files, 100_000)),
                criterion::BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

criterion_group!(benches, bench_tokens, bench_pack);
criterion_main!(benches);

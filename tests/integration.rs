//! End-to-end tests: real directories, real walks, real output.

use std::fs;
use std::path::Path;

use ctxpack::{render, walk, Format, Heuristic, Options, SkipReason, TokenCounter};

/// Build a small repository on disk and return its temp dir.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();

    fs::write(root.join("README.md"), "# demo\n\nA demonstration.\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    fs::write(root.join(".gitignore"), "/target\nsecret.txt\n").unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"hi\"); }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn add(a: u8, b: u8) -> u8 { a + b }\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/it.rs"),
        "#[test]\nfn t() { assert!(true); }\n",
    )
    .unwrap();

    // Ignored by .gitignore.
    fs::write(root.join("target/debug/huge.bin"), "junk").unwrap();
    fs::write(root.join("secret.txt"), "hunter2").unwrap();

    // Binary: contains a NUL byte.
    fs::write(root.join("src/logo.png"), [0x89, 0x50, 0x00, 0x01]).unwrap();

    // Hidden.
    fs::write(root.join(".env"), "KEY=value\n").unwrap();

    dir
}

fn opts(root: &Path) -> Options {
    Options {
        budget: usize::MAX,
        ..Options::for_root(root)
    }
}

fn names(packed: &ctxpack::Packed) -> Vec<String> {
    packed
        .files
        .iter()
        .map(|f| f.rel.display().to_string().replace('\\', "/"))
        .collect()
}

#[test]
fn packs_a_repository_end_to_end() {
    let dir = fixture();
    let packed = ctxpack::run(&opts(dir.path())).unwrap();
    let got = names(&packed);

    assert!(got.contains(&"README.md".to_string()));
    assert!(got.contains(&"src/main.rs".to_string()));
    assert!(got.contains(&"src/lib.rs".to_string()));
    assert!(packed.tokens > 0);
}

#[test]
fn gitignored_paths_are_not_packed() {
    let dir = fixture();
    let packed = ctxpack::run(&opts(dir.path())).unwrap();
    let got = names(&packed);

    assert!(!got.iter().any(|p| p.starts_with("target/")));
    assert!(!got.contains(&"secret.txt".to_string()));
}

#[test]
fn no_ignore_flag_reveals_ignored_paths() {
    let dir = fixture();
    let mut o = opts(dir.path());
    o.walk.respect_ignore = false;
    let packed = ctxpack::run(&o).unwrap();
    assert!(names(&packed).contains(&"secret.txt".to_string()));
}

#[test]
fn binary_files_are_skipped_with_a_reason() {
    let dir = fixture();
    let packed = ctxpack::run(&opts(dir.path())).unwrap();

    assert!(!names(&packed).contains(&"src/logo.png".to_string()));
    assert!(packed
        .skipped
        .iter()
        .any(|s| s.rel.ends_with("logo.png") && s.reason == SkipReason::Binary));
}

#[test]
fn hidden_files_are_excluded_by_default_and_included_on_request() {
    let dir = fixture();

    let packed = ctxpack::run(&opts(dir.path())).unwrap();
    assert!(!names(&packed).contains(&".env".to_string()));

    let mut o = opts(dir.path());
    o.walk.hidden = true;
    let packed = ctxpack::run(&o).unwrap();
    assert!(names(&packed).contains(&".env".to_string()));
}

#[test]
fn include_globs_narrow_the_walk() {
    let dir = fixture();
    let mut o = opts(dir.path());
    o.walk.include = vec!["*.rs".to_string()];
    let packed = ctxpack::run(&o).unwrap();

    assert!(!names(&packed).is_empty());
    assert!(names(&packed)
        .iter()
        .all(|p| Path::new(p).extension().is_some_and(|e| e == "rs")));
}

#[test]
fn exclude_beats_include() {
    let dir = fixture();
    let mut o = opts(dir.path());
    o.walk.include = vec!["*.rs".to_string()];
    o.walk.exclude = vec!["tests/*".to_string()];
    let packed = ctxpack::run(&o).unwrap();

    assert!(names(&packed).contains(&"src/main.rs".to_string()));
    assert!(!names(&packed).contains(&"tests/it.rs".to_string()));
}

#[test]
fn oversized_files_are_skipped() {
    let dir = fixture();
    fs::write(dir.path().join("src/big.rs"), "x".repeat(5000)).unwrap();

    let mut o = opts(dir.path());
    o.walk.max_file_bytes = 1000;
    let packed = ctxpack::run(&o).unwrap();

    assert!(!names(&packed).contains(&"src/big.rs".to_string()));
    assert!(packed
        .skipped
        .iter()
        .any(|s| s.rel.ends_with("big.rs") && s.reason == SkipReason::TooLarge));
}

#[test]
fn a_tight_budget_keeps_the_readme_and_drops_the_rest() {
    let dir = fixture();
    let mut o = opts(dir.path());
    o.budget = 12;
    let packed = ctxpack::run(&o).unwrap();

    assert!(packed.tokens <= 12);
    assert!(names(&packed).contains(&"README.md".to_string()));
    assert!(packed.dropped_for_budget() > 0);
}

#[test]
fn pinned_files_get_first_claim_on_the_budget() {
    let dir = fixture();
    let body = fs::read_to_string(dir.path().join("tests/it.rs")).unwrap();
    let cost = Heuristic.count(&body);

    // Exactly enough room for the pinned file and nothing else. Without the
    // pin, tests/it.rs ranks below README.md and src/*.rs and would lose.
    let mut o = opts(dir.path());
    o.budget = cost;
    o.walk.pin = vec!["tests/it.rs".to_string()];
    let packed = ctxpack::run(&o).unwrap();

    assert!(names(&packed).contains(&"tests/it.rs".to_string()));
    assert!(packed.tokens <= cost);
}

#[test]
fn a_pin_too_big_for_the_budget_is_reported_not_smuggled_in() {
    // The budget is a hard ceiling. A pin cannot buy its way past it.
    let dir = fixture();
    let mut o = opts(dir.path());
    o.budget = 1;
    o.walk.pin = vec!["tests/it.rs".to_string()];
    let packed = ctxpack::run(&o).unwrap();

    assert!(packed.tokens <= 1);
    assert!(!names(&packed).contains(&"tests/it.rs".to_string()));
    assert!(packed
        .skipped
        .iter()
        .any(|s| s.rel.ends_with("it.rs") && s.reason == SkipReason::OverBudget));
}

#[test]
fn pinned_files_bypass_the_size_ceiling() {
    let dir = fixture();
    fs::write(dir.path().join("src/big.rs"), "x".repeat(5000)).unwrap();

    let mut o = opts(dir.path());
    o.walk.max_file_bytes = 100;
    o.walk.pin = vec!["src/big.rs".to_string()];
    let packed = ctxpack::run(&o).unwrap();

    assert!(names(&packed).contains(&"src/big.rs".to_string()));
}

#[test]
fn output_is_byte_for_byte_reproducible() {
    let dir = fixture();
    let a = ctxpack::run(&opts(dir.path())).unwrap();
    let b = ctxpack::run(&opts(dir.path())).unwrap();

    let sa = render::to_string(&a, dir.path(), Format::Markdown).unwrap();
    let sb = render::to_string(&b, dir.path(), Format::Markdown).unwrap();
    assert_eq!(sa, sb);
}

#[test]
fn every_format_renders_the_same_file_set() {
    let dir = fixture();
    let packed = ctxpack::run(&opts(dir.path())).unwrap();

    for format in [Format::Markdown, Format::Xml, Format::Json] {
        let out = render::to_string(&packed, dir.path(), format).unwrap();
        assert!(out.contains("main.rs"), "{format:?} lost src/main.rs");
        assert!(!out.is_empty());
    }
}

#[test]
fn json_output_is_valid_json() {
    let dir = fixture();
    let packed = ctxpack::run(&opts(dir.path())).unwrap();
    let out = render::to_string(&packed, dir.path(), Format::Json).unwrap();

    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["files"].as_array().unwrap().len() >= 3);
    assert!(v["tokens"].as_u64().unwrap() > 0);
}

#[test]
fn an_empty_directory_packs_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let packed = ctxpack::run(&opts(dir.path())).unwrap();

    assert!(packed.files.is_empty());
    assert_eq!(packed.tokens, 0);

    let out = render::to_string(&packed, dir.path(), Format::Markdown).unwrap();
    assert!(out.contains("0 files"));
}

#[test]
fn a_missing_root_is_an_error_not_a_panic() {
    let o = opts(Path::new("/definitely/does/not/exist"));
    assert!(ctxpack::run(&o).is_err());
}

#[test]
fn a_bad_glob_is_reported() {
    let dir = fixture();
    let mut o = opts(dir.path());
    o.walk.include = vec!["src/[".to_string()];
    let err = ctxpack::run(&o).unwrap_err();
    assert!(err.to_string().contains("glob"));
}

#[test]
fn collect_default_is_equivalent_to_default_options() {
    let dir = fixture();
    let (files, _) = walk::collect_default(dir.path(), &Heuristic).unwrap();
    assert!(!files.is_empty());
}

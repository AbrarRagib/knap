//! Turning a [`Packed`] set into something you can paste into a model.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use crate::error::{Error, Result};
use crate::pack::Packed;

/// Output shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Fenced code blocks under headings. Readable by humans and models alike.
    #[default]
    Markdown,
    /// One `<file>` element per file. Claude follows this structure closely.
    Xml,
    /// Machine-readable, for piping into your own tooling.
    Json,
}

impl Format {
    /// Parse a format from a lowercase name.
    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "md" | "markdown" => Some(Self::Markdown),
            "xml" => Some(Self::Xml),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

/// Map a file extension to a Markdown code-fence language tag.
fn fence_language(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" => "javascript",
        "jsx" => "jsx",
        "go" => "go",
        "rb" => "ruby",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "c" | "h" => "c",
        "cc" | "cpp" | "hpp" => "cpp",
        "cs" => "csharp",
        "php" => "php",
        "swift" => "swift",
        "scala" => "scala",
        "ex" | "exs" => "elixir",
        "zig" => "zig",
        "lua" => "lua",
        "sh" | "bash" => "bash",
        "sql" => "sql",
        "toml" => "toml",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "html" => "html",
        "css" => "css",
        "scss" => "scss",
        "md" | "mdx" => "markdown",
        "proto" => "protobuf",
        _ => "",
    }
}

/// The longest run of backticks in `s`, so fences can always outgrow it.
fn longest_backtick_run(s: &str) -> usize {
    let mut best = 0;
    let mut run = 0;
    for c in s.chars() {
        if c == '`' {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// Escape the five XML predefined entities.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[derive(Default)]
struct Node {
    children: BTreeMap<String, Node>,
    is_file: bool,
}

fn insert(node: &mut Node, parts: &[String]) {
    let Some((head, tail)) = parts.split_first() else {
        node.is_file = true;
        return;
    };
    let child = node.children.entry(head.clone()).or_default();
    if tail.is_empty() {
        child.is_file = true;
    } else {
        insert(child, tail);
    }
}

fn draw(node: &Node, prefix: &str, out: &mut String) {
    let total = node.children.len();
    for (i, (name, child)) in node.children.iter().enumerate() {
        let last = i + 1 == total;
        let connector = if last { "└── " } else { "├── " };
        out.push_str(prefix);
        out.push_str(connector);
        out.push_str(name);
        if !child.is_file {
            out.push('/');
        }
        out.push('\n');
        let next = format!("{prefix}{}", if last { "    " } else { "│   " });
        draw(child, &next, out);
    }
}

/// Render an ASCII tree of the given relative paths.
///
/// ```
/// use std::path::PathBuf;
/// use ctxpack::render::tree;
///
/// let t = tree(&[PathBuf::from("src/lib.rs"), PathBuf::from("README.md")]);
/// assert!(t.contains("src/"));
/// assert!(t.contains("README.md"));
/// ```
#[must_use]
pub fn tree(paths: &[std::path::PathBuf]) -> String {
    let mut root = Node::default();
    for p in paths {
        let parts: Vec<String> = p
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if !parts.is_empty() {
            insert(&mut root, &parts);
        }
    }
    let mut out = String::new();
    draw(&root, "", &mut out);
    out
}

/// The label used for the repository in output headers.
fn root_label(root: &Path) -> String {
    root.canonicalize()
        .ok()
        .as_deref()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| root.display().to_string())
}

fn render_markdown(packed: &Packed, root: &Path, w: &mut impl Write) -> std::io::Result<()> {
    let paths: Vec<_> = packed.files.iter().map(|f| f.rel.clone()).collect();
    writeln!(w, "# Repository: {}", root_label(root))?;
    writeln!(w)?;
    writeln!(
        w,
        "{} files, ~{} tokens. Generated by ctxpack.",
        packed.files.len(),
        packed.tokens
    )?;
    writeln!(w)?;
    writeln!(w, "## Structure")?;
    writeln!(w)?;
    writeln!(w, "```text")?;
    write!(w, "{}", tree(&paths))?;
    writeln!(w, "```")?;
    writeln!(w)?;
    writeln!(w, "## Files")?;
    for f in &packed.files {
        let lang = fence_language(&f.rel);
        let fence = "`".repeat(longest_backtick_run(&f.contents).max(2) + 1);
        writeln!(w)?;
        writeln!(w, "### {}", f.rel.display())?;
        writeln!(w)?;
        writeln!(w, "{fence}{lang}")?;
        w.write_all(f.contents.as_bytes())?;
        if !f.contents.ends_with('\n') {
            writeln!(w)?;
        }
        writeln!(w, "{fence}")?;
    }
    Ok(())
}

fn render_xml(packed: &Packed, root: &Path, w: &mut impl Write) -> std::io::Result<()> {
    let paths: Vec<_> = packed.files.iter().map(|f| f.rel.clone()).collect();
    writeln!(
        w,
        "<repository name=\"{}\" files=\"{}\" tokens=\"{}\">",
        xml_escape(&root_label(root)),
        packed.files.len(),
        packed.tokens
    )?;
    writeln!(w, "  <structure>")?;
    write!(w, "{}", xml_escape(&tree(&paths)))?;
    writeln!(w, "  </structure>")?;
    for f in &packed.files {
        writeln!(
            w,
            "  <file path=\"{}\" tokens=\"{}\">",
            xml_escape(&f.rel.display().to_string()),
            f.tokens
        )?;
        w.write_all(xml_escape(&f.contents).as_bytes())?;
        if !f.contents.ends_with('\n') {
            writeln!(w)?;
        }
        writeln!(w, "  </file>")?;
    }
    writeln!(w, "</repository>")?;
    Ok(())
}

#[derive(serde::Serialize)]
struct JsonFile<'a> {
    path: String,
    tokens: usize,
    bytes: usize,
    pinned: bool,
    contents: &'a str,
}

#[derive(serde::Serialize)]
struct JsonSkip {
    path: String,
    reason: crate::walk::SkipReason,
    tokens: usize,
}

#[derive(serde::Serialize)]
struct JsonOut<'a> {
    root: String,
    tokens: usize,
    budget: Option<usize>,
    considered: usize,
    files: Vec<JsonFile<'a>>,
    skipped: Vec<JsonSkip>,
}

fn render_json(packed: &Packed, root: &Path, w: &mut impl Write) -> Result<()> {
    let out = JsonOut {
        root: root_label(root),
        tokens: packed.tokens,
        budget: if packed.budget == usize::MAX {
            None
        } else {
            Some(packed.budget)
        },
        considered: packed.considered,
        files: packed
            .files
            .iter()
            .map(|f| JsonFile {
                path: f.rel.display().to_string(),
                tokens: f.tokens,
                bytes: f.bytes,
                pinned: f.pinned,
                contents: &f.contents,
            })
            .collect(),
        skipped: packed
            .skipped
            .iter()
            .map(|s| JsonSkip {
                path: s.rel.display().to_string(),
                reason: s.reason,
                tokens: s.tokens,
            })
            .collect(),
    };
    serde_json::to_writer_pretty(&mut *w, &out)?;
    writeln!(w).map_err(Error::Write)?;
    Ok(())
}

/// Render `packed` in `format` to `w`.
///
/// # Errors
///
/// Returns [`Error::Write`] on I/O failure, or [`Error::Json`] if JSON
/// serialization fails.
pub fn render(packed: &Packed, root: &Path, format: Format, w: &mut impl Write) -> Result<()> {
    match format {
        Format::Markdown => render_markdown(packed, root, w).map_err(Error::Write),
        Format::Xml => render_xml(packed, root, w).map_err(Error::Write),
        Format::Json => render_json(packed, root, w),
    }
}

/// Render `packed` in `format` to a `String`.
///
/// # Errors
///
/// See [`render`].
pub fn to_string(packed: &Packed, root: &Path, format: Format) -> Result<String> {
    let mut buf: Vec<u8> = Vec::new();
    render(packed, root, format, &mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::pack;
    use crate::walk::SourceFile;
    use std::path::PathBuf;

    fn file(rel: &str, contents: &str) -> SourceFile {
        SourceFile {
            path: PathBuf::from(rel),
            rel: PathBuf::from(rel),
            bytes: contents.len(),
            contents: contents.to_string(),
            tokens: contents.len() / 4,
            value: 1.0,
            pinned: false,
        }
    }

    #[test]
    fn tree_nests_and_sorts() {
        let t = tree(&[
            PathBuf::from("src/b.rs"),
            PathBuf::from("src/a.rs"),
            PathBuf::from("README.md"),
        ]);
        assert!(t.contains("README.md"));
        assert!(t.contains("src/"));
        assert!(t.contains("a.rs"));
        // README sorts before src.
        let readme = t.find("README.md").unwrap();
        let src = t.find("src/").unwrap();
        assert!(readme < src);
    }

    #[test]
    fn tree_of_nothing_is_empty() {
        assert_eq!(tree(&[]), "");
    }

    #[test]
    fn markdown_fence_outgrows_embedded_backticks() {
        let p = pack(vec![file("a.md", "```\nnested\n```\n")], usize::MAX);
        let out = to_string(&p, Path::new("."), Format::Markdown).unwrap();
        assert!(out.contains("````markdown"));
    }

    #[test]
    fn markdown_includes_path_and_contents() {
        let p = pack(vec![file("src/main.rs", "fn main() {}\n")], usize::MAX);
        let out = to_string(&p, Path::new("."), Format::Markdown).unwrap();
        assert!(out.contains("### src/main.rs"));
        assert!(out.contains("```rust"));
        assert!(out.contains("fn main() {}"));
    }

    #[test]
    fn xml_escapes_markup_in_contents() {
        let p = pack(vec![file("a.html", "<div class=\"x\">&</div>")], usize::MAX);
        let out = to_string(&p, Path::new("."), Format::Xml).unwrap();
        assert!(out.contains("&lt;div"));
        assert!(out.contains("&amp;"));
        assert!(!out.contains("<div"));
    }

    #[test]
    fn json_round_trips() {
        let p = pack(vec![file("src/main.rs", "fn main() {}\n")], usize::MAX);
        let out = to_string(&p, Path::new("."), Format::Json).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["files"][0]["path"], "src/main.rs");
        assert_eq!(v["budget"], serde_json::Value::Null);
    }

    #[test]
    fn json_reports_a_finite_budget() {
        let p = pack(vec![file("a.rs", "x")], 500);
        let out = to_string(&p, Path::new("."), Format::Json).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["budget"], 500);
    }

    #[test]
    fn format_names_parse() {
        assert_eq!(Format::from_name("MD"), Some(Format::Markdown));
        assert_eq!(Format::from_name("xml"), Some(Format::Xml));
        assert_eq!(Format::from_name("nope"), None);
    }

    #[test]
    fn missing_trailing_newline_is_repaired() {
        let p = pack(vec![file("a.rs", "no newline")], usize::MAX);
        let out = to_string(&p, Path::new("."), Format::Markdown).unwrap();
        assert!(out.contains("no newline\n"));
    }

    #[test]
    fn backtick_run_is_measured() {
        assert_eq!(longest_backtick_run("a ``` b `````"), 5);
        assert_eq!(longest_backtick_run("none"), 0);
    }
}

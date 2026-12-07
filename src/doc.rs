//! Documents in a project (PDFs, papers, books, office files, notes) as Markdown,
//! for the side panel's reader and for agents (`docs_list`, `doc_read`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Kind {
    Pdf,
    Book,
    Office,
    Markdown,
    Text,
}

impl Kind {
    pub fn icon(self) -> &'static str {
        match self {
            Kind::Pdf => "▤",
            Kind::Book => "❏",
            Kind::Office => "▦",
            Kind::Markdown => "¶",
            Kind::Text => "≡",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::Pdf => "pdf",
            Kind::Book => "book",
            Kind::Office => "office",
            Kind::Markdown => "markdown",
            Kind::Text => "text",
        }
    }
    /// Read in pages (PDFium or a format reader), rather than as a text file.
    fn paged(self) -> bool {
        matches!(self, Kind::Pdf | Kind::Book | Kind::Office)
    }
}

pub fn kind_of(p: &Path) -> Option<Kind> {
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => Kind::Pdf,
        "epub" | "html" | "htm" | "xhtml" => Kind::Book,
        "docx" | "pptx" | "xlsx" | "xlsm" | "xls" | "ods" => Kind::Office,
        "md" | "markdown" | "mdx" => Kind::Markdown,
        "txt" | "rst" | "org" | "tex" | "adoc" => Kind::Text,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub rel: String,
    pub path: PathBuf,
    pub kind: Kind,
    pub size: u64,
}

const SKIP_DIRS: [&str; 10] = ["node_modules", "target", ".git", "dist", "build", ".venv", "venv", "__pycache__", ".next", "vendor"];
const MAX_ENTRIES: usize = 800;

/// Documents under `root`: git's view of the tree (tracked and untracked, ignores
/// honoured) when it is a repo, else a bounded walk. Papers and books first.
pub fn scan(root: &Path) -> Vec<Entry> {
    let mut rels: Vec<String> = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    if rels.is_empty() {
        walk(root, root, 0, &mut rels);
    }
    let mut out: Vec<Entry> = rels
        .into_iter()
        .filter_map(|rel| {
            let path = root.join(&rel);
            let kind = kind_of(&path)?;
            let size = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
            Some(Entry { rel, path, kind, size })
        })
        .collect();
    // Order: paged kinds (pdf, book, office) first, then notes; by path inside each.
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.rel.to_lowercase().cmp(&b.rel.to_lowercase())));
    out.truncate(MAX_ENTRIES);
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 6 || out.len() > 20_000 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    walk(root, &p, depth + 1, out);
                }
            }
            Ok(t) if t.is_file() => {
                if let Ok(rel) = p.strip_prefix(root) {
                    out.push(rel.to_string_lossy().into_owned());
                }
            }
            _ => {}
        }
    }
}

/// Progress from a background load.
pub enum Load {
    Meta { title: String, pages: usize },
    /// Page n's Markdown, and the pictures it shows (by marker id or image source).
    Page(usize, String, Vec<(String, crate::pic::Pic)>),
    Failed(String),
    /// A PDF, and PDFium isn't installed: the person decides whether to fetch it.
    NeedsEngine,
    /// PDFium arrived; open the document again.
    EngineReady,
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A document opened for reading, page by page.
pub enum Opened {
    Pdf(crate::docpdf::Pdf),
    Pages(crate::docfmt::Pages),
}

impl Opened {
    pub fn len(&self) -> usize {
        match self {
            Opened::Pdf(p) => p.pages,
            Opened::Pages(p) => p.pages.len(),
        }
    }
    pub fn page(&self, i: usize) -> String {
        match self {
            Opened::Pdf(p) => p.page(i),
            Opened::Pages(p) => p.pages.get(i).cloned().unwrap_or_default(),
        }
    }
    /// Page `i` for the reader: Markdown plus its pictures. Transparent pictures sit
    /// on `under` (the reader's background); PDF figures keep their white paper.
    pub fn page_with_figures(&self, i: usize, under: [u8; 3]) -> (String, Vec<(String, crate::pic::Pic)>) {
        match self {
            Opened::Pdf(p) => p.page_with_figures(i),
            Opened::Pages(p) => (self.page(i), p.figures(i, under)),
        }
    }
    fn title(&self) -> Option<String> {
        match self {
            Opened::Pdf(p) => p.title.clone(),
            Opened::Pages(p) => p.title.clone(),
        }
    }
}

/// Open any document kiln reads. A PDF without PDFium installed: `Err(pdfium::MISSING)`.
pub fn open(path: &Path) -> Result<(String, Opened), String> {
    let kind = kind_of(path).ok_or_else(|| format!("{} isn't a document kiln reads (pdf, epub, docx, pptx, xlsx, html, md, txt…); read it as a file instead", path.display()))?;
    let opened = match kind {
        Kind::Pdf => Opened::Pdf(crate::docpdf::Pdf::open(path)?),
        Kind::Book | Kind::Office => Opened::Pages(crate::docfmt::open(path)?),
        Kind::Markdown | Kind::Text => {
            let b = std::fs::read(path).map_err(|e| format!("can't read {} ({e})", path.display()))?;
            let text = String::from_utf8_lossy(&b).into_owned();
            let body = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) { plain_md(&text) } else { text };
            let source = crate::docfmt::Source::Dir(path.parent().map(Path::to_path_buf).unwrap_or_default());
            Opened::Pages(crate::docfmt::Pages { title: None, pages: vec![body], source })
        }
    };
    let title = opened.title().unwrap_or_else(|| stem(path));
    Ok((title, opened))
}

/// Reads `path` in the background, page by page; `send` returns false to stop.
pub fn load(path: PathBuf, under: [u8; 3], send: impl Fn(Load) -> bool + Send + 'static) {
    std::thread::spawn(move || match open(&path) {
        Ok((title, doc)) => {
            if !send(Load::Meta { title, pages: doc.len() }) {
                return;
            }
            for i in 0..doc.len() {
                let (md, figs) = doc.page_with_figures(i, under);
                let figs = figs.into_iter().map(|(k, p)| (k, p.for_terminal())).collect();
                if !send(Load::Page(i, md, figs)) {
                    return;
                }
            }
        }
        Err(e) if e == crate::pdfium::MISSING => {
            send(Load::NeedsEngine);
        }
        Err(e) => {
            send(Load::Failed(e));
        }
    });
}

/// Fetch PDFium in the background, then say so.
pub fn install_engine(send: impl Fn(Load) -> bool + Send + 'static) {
    std::thread::spawn(move || match crate::pdfium::install() {
        Ok(()) => {
            send(Load::EngineReady);
        }
        Err(e) => {
            send(Load::Failed(e));
        }
    });
}

/// Plain text kept as written: lines that would read as Markdown syntax are escaped.
fn plain_md(text: &str) -> String {
    text.lines()
        .map(|l| {
            let t = l.trim_start();
            if t.starts_with('#') || t.starts_with('>') || t.starts_with("```") || t.starts_with('|') {
                format!("\\{l}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("  \n")
}

/// "3", "3-7", "5-", "-4" → 1-based inclusive page range.
pub fn parse_pages(s: &str, total: usize) -> Option<(usize, usize)> {
    let s = s.trim().replace(['–', '—'], "-").replace(' ', "");
    if s.is_empty() {
        return None;
    }
    let (a, b) = match s.split_once('-') {
        Some((a, b)) => (if a.is_empty() { 1 } else { a.parse().ok()? }, if b.is_empty() { total } else { b.parse().ok()? }),
        None => {
            let n = s.parse().ok()?;
            (n, n)
        }
    };
    let (a, b) = (a.max(1), b.min(total.max(1)));
    (a <= b).then_some((a, b))
}

/// Text an agent reads: at most `budget` characters, page by page.
const BUDGET: usize = 60_000;

/// The document's text for an agent, with page markers and a note on what's left.
pub fn read_for_agent(path: &Path, pages: Option<&str>) -> Result<String, String> {
    let kind = kind_of(path).ok_or_else(|| format!("{} isn't a document kiln reads (pdf, epub, docx, pptx, xlsx, html, md, txt…); read it as a file instead", path.display()))?;
    if !kind.paged() {
        let text = std::fs::read_to_string(path).map_err(|e| format!("can't read {} ({e})", path.display()))?;
        let n = text.chars().count();
        return Ok(if n > BUDGET {
            format!("{}\n\n[cut at {BUDGET} of {n} characters]", text.chars().take(BUDGET).collect::<String>())
        } else {
            text
        });
    }
    let (title, doc) = open(path).map_err(|e| {
        if e == crate::pdfium::MISSING {
            format!("{e} It isn't installed yet. Ask the user whether to download it; if they agree, call doc_read again with setup: true.")
        } else {
            e
        }
    })?;
    let total = doc.len();
    let (a, b) = match pages {
        Some(p) => parse_pages(p, total).ok_or_else(|| format!("pages {p:?} don't fit a {total}-page document; use e.g. \"3\" or \"2-6\""))?,
        None => (1, total),
    };
    let unit = if matches!(kind, Kind::Pdf) { "page" } else { "part" };
    let mut out = String::new();
    let mut last = a.saturating_sub(1);
    for n in a..=b {
        let md = doc.page(n - 1);
        if !out.is_empty() && out.len() + md.len() > BUDGET {
            break;
        }
        out.push_str(&format!("\n\n--- {unit} {n} ---\n\n"));
        out.push_str(&md);
        last = n;
    }
    let mut head = format!("{title} · {} · {total} {unit}{} · {unit}s {a}–{last}", kind.name(), if total == 1 { "" } else { "s" });
    if last < b {
        head.push_str(&format!(" (stopped at the size limit; call doc_read with pages \"{}-{b}\" for the rest)", last + 1));
    }
    Ok(format!("{head}{out}"))
}

pub fn size_label(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{} KB", n >> 10),
        n => format!("{n} B"),
    }
}

// ---------------------------------------------------------------- agent tools

pub const TOOLS: [&str; 2] = ["docs_list", "doc_read"];

pub fn schemas() -> Value {
    json!([
        {"name":"docs_list","description":"List the documents in this project: PDFs and papers, books (epub), Word/PowerPoint/Excel files, HTML, Markdown and text notes. Use it to find a paper or doc the user mentions before reading it with doc_read.",
         "inputSchema":{"type":"object","properties":{
            "query":{"type":"string","description":"Optional words to filter paths by (case-insensitive)."}}}},
        {"name":"doc_read","description":"Read a document as Markdown: PDFs (papers, specs, books), epub, docx, pptx, xlsx, html, md, txt. Headings, lists, tables and code come through; figures show as markers. Long documents come back in parts: pass `pages` for the rest. Leave out `path` to read the document the user has open in kiln's Docs panel right now (when they say 'this paper', 'this doc').",
         "inputSchema":{"type":"object","properties":{
            "path":{"type":"string","description":"File path, relative to the project or absolute."},
            "pages":{"type":"string","description":"Optional 1-based pages, e.g. \"3\", \"2-6\", \"10-\"."},
            "setup":{"type":"boolean","description":"Download PDFium (the PDF engine, one time, about 4 MB) first. Only after the user agreed to it."}}}},
    ])
}

pub fn open_schema() -> Value {
    json!({"name":"doc_open","description":"Open a document in kiln's Docs panel beside the conversation so the user can read it (PDF, paper, epub, docx, pptx, xlsx, html, md, txt). Use when the user asks to open, show or pull up a doc or paper.",
     "inputSchema":{"type":"object","properties":{
        "path":{"type":"string","description":"File path, relative to the project or absolute."},
        "page":{"type":"integer","description":"Optional 1-based page to open at."}},
      "required":["path"]}})
}

pub fn resolve(root: &Path, p: &str) -> PathBuf {
    let p = p.trim();
    let p = p.strip_prefix("~/").map(|r| std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(r)).unwrap_or_else(|| PathBuf::from(p));
    if p.is_absolute() { p } else { root.join(p) }
}

/// `docs_list` / `doc_read` for an MCP server running in `root`. `viewing` asks kiln
/// which document the user has open.
pub fn call(root: &Path, name: &str, a: &Value, viewing: impl FnOnce() -> Result<String, String>) -> Result<String, String> {
    match name {
        "docs_list" => {
            let q = a.get("query").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let words: Vec<&str> = q.split_whitespace().collect();
            let list: Vec<Entry> = scan(root).into_iter().filter(|e| words.iter().all(|w| e.rel.to_lowercase().contains(w))).collect();
            if list.is_empty() {
                return Ok(if words.is_empty() { "no documents in this project".into() } else { format!("no documents matching {q:?}") });
            }
            Ok(list.iter().map(|e| format!("{}  ({}, {})", e.rel, e.kind.name(), size_label(e.size))).collect::<Vec<_>>().join("\n"))
        }
        "doc_read" => {
            let path = match a.get("path").and_then(|v| v.as_str()).map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => resolve(root, p),
                None => {
                    let open = viewing().unwrap_or_default();
                    if open.trim().is_empty() {
                        return Err("no document is open in kiln's Docs panel; pass path (docs_list shows them)".into());
                    }
                    PathBuf::from(open.trim())
                }
            };
            if a.get("setup").and_then(|v| v.as_bool()).unwrap_or(false) {
                crate::pdfium::install()?;
            }
            read_for_agent(&path, a.get("pages").and_then(|v| v.as_str()))
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_parse_like_people_write_them() {
        assert_eq!(parse_pages("3", 10), Some((3, 3)));
        assert_eq!(parse_pages("2-6", 10), Some((2, 6)));
        assert_eq!(parse_pages("8-", 10), Some((8, 10)));
        assert_eq!(parse_pages("-2", 10), Some((1, 2)));
        assert_eq!(parse_pages("4 – 30", 10), Some((4, 10)));
        assert_eq!(parse_pages("12", 10), None);
        assert_eq!(parse_pages("x", 10), None);
    }

    #[test]
    fn kinds_and_scan_find_documents_not_code() {
        let d = std::env::temp_dir().join(format!("kiln-doc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("papers")).unwrap();
        std::fs::create_dir_all(d.join("node_modules/x")).unwrap();
        std::fs::write(d.join("papers/attention.pdf"), b"%PDF-1.4").unwrap();
        std::fs::write(d.join("NOTES.md"), "# hi").unwrap();
        std::fs::write(d.join("main.rs"), "fn main(){}").unwrap();
        std::fs::write(d.join("node_modules/x/README.md"), "no").unwrap();
        let rels: Vec<String> = scan(&d).into_iter().map(|e| e.rel).collect();
        assert_eq!(rels, vec!["papers/attention.pdf".to_string(), "NOTES.md".to_string()]);
        let md = read_for_agent(&d.join("NOTES.md"), None).unwrap();
        assert_eq!(md, "# hi");
        assert!(read_for_agent(&d.join("main.rs"), None).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}

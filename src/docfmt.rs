//! Documents that aren't PDFs, as Markdown pages: EPUB (one page per chapter), HTML,
//! Word (.docx), PowerPoint (.pptx, one page per slide) and spreadsheets (.xlsx, .ods,
//! one page per sheet). Pure Rust: zip, roxmltree, htmd, calamine.

use std::io::Read;
use std::path::Path;

/// A document read whole: its title and pages.
pub struct Pages {
    pub title: Option<String>,
    pub pages: Vec<String>,
    /// Where `![alt](src)` pictures in the pages are read from.
    pub source: Source,
}

/// What image paths in a document's Markdown are relative to.
pub enum Source {
    None,
    /// Paths inside a zip (EPUB, docx, pptx), already made absolute in the archive.
    Zip(std::path::PathBuf),
    /// Paths relative to a folder (HTML and Markdown files).
    Dir(std::path::PathBuf),
}

impl Pages {
    /// The pictures page `i` shows, decoded. Remote and vector images are skipped:
    /// kiln reads only what is on disk, and draws pixels.
    pub fn figures(&self, i: usize, under: [u8; 3]) -> Vec<(String, crate::pic::Pic)> {
        let Some(md) = self.pages.get(i) else { return Vec::new() };
        let srcs = crate::pic::sources(md);
        if srcs.is_empty() {
            return Vec::new();
        }
        let mut zip = match &self.source {
            Source::Zip(p) => archive(p).ok(),
            _ => None,
        };
        let mut out = Vec::new();
        for src in srcs {
            let lower = src.to_ascii_lowercase();
            if lower.ends_with(".svg") || lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("//") {
                continue;
            }
            let bytes = if let Some(data) = lower.starts_with("data:image/").then(|| src.split_once(";base64,").map(|(_, d)| d)).flatten() {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()
            } else {
                match (&self.source, zip.as_mut()) {
                    (Source::Zip(_), Some(z)) => z.by_name(&percent_decode(&src)).ok().and_then(|mut e| {
                        let mut b = Vec::new();
                        e.read_to_end(&mut b).ok().map(|_| b)
                    }),
                    (Source::Dir(dir), _) => {
                        let rel = percent_decode(src.trim_start_matches("file://"));
                        let p = if Path::new(&rel).is_absolute() { std::path::PathBuf::from(rel) } else { dir.join(rel) };
                        // Pictures only: never read something big by accident.
                        std::fs::metadata(&p).ok().filter(|m| m.is_file() && m.len() < 40 << 20).and_then(|_| std::fs::read(&p).ok())
                    }
                    _ => None,
                }
            };
            if let Some(pic) = bytes.and_then(|b| crate::pic::Pic::decode(&b, under)) {
                out.push((src, pic));
            }
        }
        out
    }
}

/// `rel` resolved against the folder `dir` inside an archive ("a/b/" + "../c" = "a/c").
fn join_in_zip(dir: &str, rel: &str) -> String {
    if let Some(abs) = rel.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Image sources in `md` rewritten from relative to `dir` to absolute in the archive.
fn rebase_images(md: &str, dir: &str) -> String {
    let mut out = md.to_string();
    for src in crate::pic::sources(md) {
        let lower = src.to_ascii_lowercase();
        if lower.contains("://") || lower.starts_with("data:") {
            continue;
        }
        let abs = join_in_zip(dir, &src);
        out = out.replace(&format!("]({src})"), &format!("]({abs})")).replace(&format!("]({src} \""), &format!("]({abs} \""));
    }
    out
}

/// A part's relationships (`_rels/x.xml.rels`): id → target, resolved in the archive.
fn rels(z: &mut zip::ZipArchive<std::fs::File>, part: &str) -> std::collections::HashMap<String, String> {
    let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
    let Some(xml) = entry(z, &format!("{dir}/_rels/{file}.rels")) else { return Default::default() };
    let Ok(doc) = roxmltree::Document::parse(&xml) else { return Default::default() };
    named(doc.root(), "Relationship")
        .filter(|r| attr(*r, "TargetMode") != Some("External"))
        .filter_map(|r| Some((attr(r, "Id")?.to_string(), join_in_zip(dir, attr(r, "Target")?))))
        .collect()
}

/// Pictures embedded in `n` (Word and PowerPoint `a:blip`s), as Markdown images.
fn blips(n: roxmltree::Node, rels: &std::collections::HashMap<String, String>) -> Vec<String> {
    named(n, "blip").filter_map(|b| attr(b, "embed")).filter_map(|id| rels.get(id)).map(|t| format!("![image]({t})")).collect()
}

pub fn open(path: &Path) -> Result<Pages, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "epub" => epub(path),
        "html" | "htm" | "xhtml" => {
            let html = std::fs::read(path).map_err(|e| format!("can't read {} ({e})", path.display()))?;
            let html = String::from_utf8_lossy(&html);
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            Ok(Pages { title: html_title(&html), pages: vec![html_md(&html)], source: Source::Dir(dir) })
        }
        "docx" => docx(path),
        "pptx" => pptx(path),
        "xlsx" | "xlsm" | "xls" | "ods" => sheets(path),
        _ => Err(format!("{} isn't a format kiln reads", path.display())),
    }
}

fn archive(path: &Path) -> Result<zip::ZipArchive<std::fs::File>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("can't read {} ({e})", path.display()))?;
    zip::ZipArchive::new(f).map_err(|e| format!("{} isn't a valid archive ({e})", path.display()))
}

fn entry(z: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut e = z.by_name(name).ok()?;
    let mut s = String::new();
    e.read_to_string(&mut s).ok()?;
    Some(s)
}

fn html_md(html: &str) -> String {
    let conv = htmd::HtmlToMarkdown::builder().skip_tags(vec!["script", "style", "head", "nav", "svg"]).build();
    conv.convert(html).unwrap_or_default().trim().to_string()
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let a = lower.find("<title")?;
    let a = a + lower[a..].find('>')? + 1;
    let b = a + lower[a..].find("</title")?;
    Some(html[a..b].trim().to_string()).filter(|t| !t.is_empty())
}

/// An element's local-name attribute, namespace aside.
fn attr<'a>(n: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}

fn named<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = roxmltree::Node<'a, 'i>> + 'a {
    n.descendants().filter(move |d| d.is_element() && d.tag_name().name() == name)
}

/// dc:title from an OOXML docProps/core.xml or an EPUB package.
fn dc_title(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    named(doc.root(), "title").next().and_then(|t| t.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

fn epub(path: &Path) -> Result<Pages, String> {
    let mut z = archive(path)?;
    let container = entry(&mut z, "META-INF/container.xml").ok_or("not an EPUB: no META-INF/container.xml")?;
    let opf_path = {
        let doc = roxmltree::Document::parse(&container).map_err(|e| e.to_string())?;
        named(doc.root(), "rootfile").find_map(|r| attr(r, "full-path")).ok_or("EPUB names no package file")?.to_string()
    };
    let opf = entry(&mut z, &opf_path).ok_or("EPUB package file is missing")?;
    let base = opf_path.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
    let doc = roxmltree::Document::parse(&opf).map_err(|e| e.to_string())?;
    let title = dc_title(&opf);
    let items: std::collections::HashMap<&str, &str> = named(doc.root(), "item").filter_map(|i| Some((attr(i, "id")?, attr(i, "href")?))).collect();
    let spine: Vec<String> = named(doc.root(), "itemref").filter_map(|r| items.get(attr(r, "idref")?)).map(|h| format!("{base}{}", h.split('#').next().unwrap_or(h))).collect();
    let mut pages = Vec::new();
    for href in spine {
        let href = percent_decode(&href);
        if let Some(html) = entry(&mut z, &href) {
            let dir = href.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let md = rebase_images(&html_md(&html), dir);
            if !md.trim().is_empty() {
                pages.push(md);
            }
        }
    }
    if pages.is_empty() {
        return Err("the EPUB has no readable chapters".into());
    }
    Ok(Pages { title, pages, source: Source::Zip(path.to_path_buf()) })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A Word paragraph as Markdown: headings from their style, list items, bold/italic runs.
fn docx_para(p: roxmltree::Node) -> String {
    let style = named(p, "pStyle").next().and_then(|s| attr(s, "val")).unwrap_or("");
    let is_heading = style.to_ascii_lowercase().starts_with("heading") || style.eq_ignore_ascii_case("title");
    let mut text = String::new();
    for r in p.children().filter(|c| c.is_element() && matches!(c.tag_name().name(), "r" | "hyperlink")) {
        let runs: Vec<roxmltree::Node> = if r.tag_name().name() == "r" { vec![r] } else { r.children().filter(|c| c.tag_name().name() == "r").collect() };
        for run in runs {
            let bold = named(run, "b").next().is_some_and(|b| !matches!(attr(b, "val"), Some("0" | "false")));
            let italic = named(run, "i").next().is_some_and(|i| !matches!(attr(i, "val"), Some("0" | "false")));
            let mut t = String::new();
            for n in run.descendants() {
                match n.tag_name().name() {
                    "t" => t.push_str(n.text().unwrap_or("")),
                    "tab" => t.push(' '),
                    "br" => t.push_str("  \n"),
                    _ => {}
                }
            }
            if (bold || italic) && !t.trim().is_empty() && !is_heading {
                let (lead, rest) = t.split_at(t.len() - t.trim_start().len());
                let trail = &rest[rest.trim_end().len()..];
                let mark = match (bold, italic) {
                    (true, true) => "***",
                    (true, false) => "**",
                    (false, true) => "*",
                    _ => "",
                };
                text.push_str(&format!("{lead}{mark}{}{mark}{trail}", rest.trim()));
            } else {
                text.push_str(&t);
            }
        }
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        return text;
    }
    let lower = style.to_ascii_lowercase();
    if lower == "title" {
        return format!("# {text}");
    }
    if let Some(n) = lower.strip_prefix("heading").and_then(|n| n.trim().parse::<usize>().ok()) {
        return format!("{} {text}", "#".repeat((n + 1).min(6)));
    }
    if named(p, "numPr").next().is_some() || lower.contains("list") {
        return format!("- {text}");
    }
    text
}

fn table_md(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let line = |r: &[String]| {
        let mut cells: Vec<String> = r.iter().map(|c| c.replace('|', "\\|").replace(['\r', '\n'], " ")).collect();
        cells.resize(cols, String::new());
        format!("| {} |", cells.join(" | "))
    };
    let mut out = vec![line(&rows[0]), format!("|{}", " --- |".repeat(cols))];
    out.extend(rows[1..].iter().map(|r| line(r)));
    out.join("\n")
}

fn docx_blocks(container: roxmltree::Node, links: &std::collections::HashMap<String, String>, blocks: &mut Vec<String>) {
    for n in container.children().filter(|c| c.is_element()) {
        match n.tag_name().name() {
            "p" => {
                let md = docx_para(n);
                // Pictures in the paragraph go after its text, each on its own.
                let pics = blips(n, links);
                if !md.is_empty() {
                    // List items in a row stay one list.
                    if md.starts_with("- ") && blocks.last().is_some_and(|b| b.starts_with("- ")) {
                        let last = blocks.last_mut().unwrap();
                        last.push('\n');
                        last.push_str(&md);
                    } else {
                        blocks.push(md);
                    }
                }
                blocks.extend(pics);
            }
            "tbl" => {
                let rows: Vec<Vec<String>> = n
                    .children()
                    .filter(|r| r.tag_name().name() == "tr")
                    .map(|r| r.children().filter(|c| c.tag_name().name() == "tc").map(|c| named(c, "p").map(docx_para).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")).collect())
                    .collect();
                if !rows.is_empty() {
                    blocks.push(table_md(&rows));
                }
                blocks.extend(blips(n, links));
            }
            "sdt" => {
                for content in n.children().filter(|c| c.is_element() && c.tag_name().name() == "sdtContent") {
                    docx_blocks(content, links, blocks);
                }
            }
            _ => {}
        }
    }
}

fn docx(path: &Path) -> Result<Pages, String> {
    let mut z = archive(path)?;
    let xml = entry(&mut z, "word/document.xml").ok_or("not a Word document: no word/document.xml")?;
    let title = entry(&mut z, "docProps/core.xml").and_then(|c| dc_title(&c));
    let doc = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let body = named(doc.root(), "body").next().ok_or("the document has no body")?;
    let links = rels(&mut z, "word/document.xml");
    let mut blocks: Vec<String> = Vec::new();
    docx_blocks(body, &links, &mut blocks);
    Ok(Pages { title, pages: vec![blocks.join("\n\n")], source: Source::Zip(path.to_path_buf()) })
}

fn pptx_slide_order(z: &mut zip::ZipArchive<std::fs::File>) -> Vec<(usize, String)> {
    if let Some(pres) = entry(z, "ppt/presentation.xml")
        && let Ok(doc) = roxmltree::Document::parse(&pres)
    {
        let rmap = rels(z, "ppt/presentation.xml");
        let ordered: Vec<(usize, String)> = named(doc.root(), "sldId")
            .filter_map(|s| s.attributes().find(|a| a.name() == "id" && a.namespace().is_some()).map(|a| a.value()))
            .filter_map(|id| rmap.get(id).cloned())
            .enumerate()
            .map(|(i, name)| (i + 1, name))
            .collect();
        if !ordered.is_empty() {
            return ordered;
        }
    }
    let mut slides: Vec<(usize, String)> = (0..z.len())
        .filter_map(|i| {
            let name = z.by_index(i).ok()?.name().to_string();
            let n = name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse().ok()?;
            Some((n, name))
        })
        .collect();
    slides.sort();
    slides
}

fn pptx_para_text(p: roxmltree::Node) -> String {
    named(p, "t").filter_map(|t| t.text()).collect::<String>().trim().to_string()
}

fn pptx_table(tbl: roxmltree::Node) -> String {
    let rows: Vec<Vec<String>> = tbl
        .children()
        .filter(|r| r.is_element() && r.tag_name().name() == "tr")
        .map(|r| {
            r.children()
                .filter(|c| c.is_element() && c.tag_name().name() == "tc")
                .map(|c| named(c, "p").map(pptx_para_text).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "))
                .collect()
        })
        .collect();
    table_md(&rows)
}

fn pptx(path: &Path) -> Result<Pages, String> {
    let mut z = archive(path)?;
    let title = entry(&mut z, "docProps/core.xml").and_then(|c| dc_title(&c));
    let slides = pptx_slide_order(&mut z);
    let mut pages = Vec::new();
    for (n, name) in slides {
        let Some(xml) = entry(&mut z, &name) else { continue };
        let Ok(doc) = roxmltree::Document::parse(&xml) else { continue };
        let mut paras: Vec<String> = Vec::new();
        let mut tables: Vec<String> = Vec::new();
        for node in doc.root().descendants().filter(|d| d.is_element()) {
            match node.tag_name().name() {
                "tbl" => {
                    let md = pptx_table(node);
                    if !md.is_empty() {
                        tables.push(md);
                    }
                }
                "p" if !node.ancestors().any(|a| a.is_element() && a.tag_name().name() == "tbl") => {
                    let t = pptx_para_text(node);
                    if !t.is_empty() {
                        paras.push(t);
                    }
                }
                _ => {}
            }
        }
        let mut md = match paras.first() {
            Some(t) => format!("## {n}. {t}"),
            None => format!("## Slide {n}"),
        };
        for p in paras.iter().skip(1) {
            md.push_str(&format!("\n- {p}"));
        }
        for tbl in tables {
            md.push_str(&format!("\n\n{tbl}"));
        }
        let slide_rels = rels(&mut z, &name);
        for pic in blips(doc.root(), &slide_rels) {
            md.push_str(&format!("\n\n{pic}"));
        }
        let notes_target = slide_rels.values().find(|t| t.contains("notesSlides/notesSlide")).cloned();
        if let Some(notes_path) = notes_target
            && let Some(notes_xml) = entry(&mut z, &notes_path)
            && let Ok(ndoc) = roxmltree::Document::parse(&notes_xml)
        {
            let notes: Vec<String> = named(ndoc.root(), "p")
                .filter(|p| !named(*p, "fld").any(|f| attr(f, "type") == Some("slidenum")))
                .map(pptx_para_text)
                .filter(|t| !t.is_empty())
                .collect();
            if !notes.is_empty() {
                md.push_str(&format!("\n\n> Notes: {}", notes.join(" ")));
            }
        }
        pages.push(md);
    }
    if pages.is_empty() {
        return Err("the presentation has no slides".into());
    }
    Ok(Pages { title, pages, source: Source::Zip(path.to_path_buf()) })
}

const MAX_ROWS: usize = 300;
const MAX_COLS: usize = 26;

fn sheets(path: &Path) -> Result<Pages, String> {
    use calamine::Reader;
    let mut wb = calamine::open_workbook_auto(path).map_err(|e| format!("can't open {} ({e})", path.display()))?;
    let mut pages = Vec::new();
    for name in wb.sheet_names() {
        let Ok(range) = wb.worksheet_range(&name) else { continue };
        let total = range.height();
        let wide = range.width() > MAX_COLS;
        let rows: Vec<Vec<String>> = range.rows().take(MAX_ROWS).map(|r| r.iter().take(MAX_COLS).map(|c| c.to_string()).collect()).collect();
        let mut md = format!("## {name}\n\n");
        if rows.iter().all(|r| r.iter().all(|c| c.trim().is_empty())) {
            md.push_str("*(empty)*");
        } else {
            md.push_str(&table_md(&rows));
            if total > MAX_ROWS {
                md.push_str(&format!("\n\n*{} more rows not shown*", total - MAX_ROWS));
            }
            if wide {
                md.push_str(&format!("\n\n*only first {MAX_COLS} columns shown*"));
            }
        }
        pages.push(md);
    }
    if pages.is_empty() {
        return Err("the workbook has no sheets".into());
    }
    Ok(Pages { title: None, pages, source: Source::None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(path: &Path, files: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn word_epub_and_slides_come_out_as_markdown() {
        let d = std::env::temp_dir().join(format!("kiln-docfmt-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let w = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Plan</w:t></w:r></w:p>
            <w:p><w:r><w:t xml:space="preserve">Ship the </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>reader</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>one</w:t></w:r></w:p><w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>two</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr>
                   <w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            </w:body></w:document>"#;
        zip_with(&d.join("a.docx"), &[("word/document.xml", w)]);
        let p = open(&d.join("a.docx")).unwrap();
        assert_eq!(p.pages[0], "## Plan\n\nShip the **reader**.\n\n- one\n- two\n\n| a | b |\n| --- | --- |\n| 1 | 2 |");

        zip_with(&d.join("b.epub"), &[
            ("META-INF/container.xml", r#"<container><rootfiles><rootfile full-path="OEBPS/c.opf"/></rootfiles></container>"#),
            ("OEBPS/c.opf", r#"<package xmlns:dc="http://purl.org/dc/elements/1.1/"><metadata><dc:title>A Book</dc:title></metadata>
                <manifest><item id="x" href="one.xhtml"/><item id="y" href="two.xhtml"/></manifest><spine><itemref idref="x"/><itemref idref="y"/></spine></package>"#),
            ("OEBPS/one.xhtml", "<html><body><h1>One</h1><p>first <em>chapter</em></p></body></html>"),
            ("OEBPS/two.xhtml", "<html><body><h1>Two</h1></body></html>"),
        ]);
        let b = open(&d.join("b.epub")).unwrap();
        assert_eq!(b.title.as_deref(), Some("A Book"));
        assert_eq!(b.pages.len(), 2);
        assert!(b.pages[0].starts_with("# One") && b.pages[0].contains("first *chapter*"), "{}", b.pages[0]);

        let s = r#"<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>Roadmap</a:t></a:r></a:p><a:p><a:r><a:t>Q1: reader</a:t></a:r></a:p></p:sld>"#;
        zip_with(&d.join("c.pptx"), &[("ppt/slides/slide2.xml", s), ("ppt/slides/slide10.xml", s)]);
        let c = open(&d.join("c.pptx")).unwrap();
        assert_eq!(c.pages, vec!["## 2. Roadmap\n- Q1: reader".to_string(), "## 10. Roadmap\n- Q1: reader".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pictures_in_word_files_come_through() {
        let d = std::env::temp_dir().join(format!("kiln-docfmt-pic-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(8, 4, image::Rgba([200, 80, 20, 255])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let w = r#"<w:document xmlns:w="w" xmlns:a="a" xmlns:r="r"><w:body>
            <w:p><w:r><w:t>Logo:</w:t></w:r><w:r><w:drawing><a:blip r:embed="rId7"/></w:drawing></w:r></w:p></w:body></w:document>"#;
        let rels = r#"<Relationships><Relationship Id="rId7" Target="media/logo.png"/></Relationships>"#;
        let path = d.join("p.docx");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, body) in [("word/document.xml", w.as_bytes()), ("word/_rels/document.xml.rels", rels.as_bytes()), ("word/media/logo.png", &png[..])] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(body).unwrap();
        }
        z.finish().unwrap();
        let p = open(&path).unwrap();
        assert_eq!(p.pages[0], "Logo:\n\n![image](word/media/logo.png)");
        let figs = p.figures(0, [0, 0, 0]);
        assert_eq!(figs.len(), 1);
        assert_eq!((figs[0].0.as_str(), figs[0].1.w, figs[0].1.h), ("word/media/logo.png", 8, 4));
        assert_eq!(join_in_zip("OEBPS/text", "../images/a.png"), "OEBPS/images/a.png");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn docx_sdt_italic_and_pptx_order_tables_notes_work() {
        let d = std::env::temp_dir().join(format!("kiln-docfmt-rich-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let w = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:sdt><w:sdtContent><w:p><w:r><w:rPr><w:i/></w:rPr><w:t>Summary</w:t></w:r></w:p></w:sdtContent></w:sdt>
            </w:body></w:document>"#;
        zip_with(&d.join("sdt.docx"), &[("word/document.xml", w)]);
        let docx_pages = open(&d.join("sdt.docx")).unwrap();
        assert_eq!(docx_pages.pages[0], "*Summary*");

        let pres = r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId1"/></p:sldIdLst></p:presentation>"#;
        let pres_rels = r#"<Relationships><Relationship Id="rId1" Target="slides/slide1.xml"/><Relationship Id="rId2" Target="slides/slide2.xml"/></Relationships>"#;
        let s1 = r#"<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>Second</a:t></a:r></a:p></p:sld>"#;
        let s2 = r#"<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>First</a:t></a:r></a:p><a:tbl><a:tr><a:tc><a:p><a:r><a:t>K</a:t></a:r></a:p></a:tc><a:tc><a:p><a:r><a:t>V</a:t></a:r></a:p></a:tc></a:tr><a:tr><a:tc><a:p><a:r><a:t>x</a:t></a:r></a:p></a:tc><a:tc><a:p><a:r><a:t>1</a:t></a:r></a:p></a:tc></a:tr></a:tbl></p:sld>"#;
        let s2_rels = r#"<Relationships><Relationship Id="rId9" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#;
        let notes1 = r#"<p:notes xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>Mention Q4</a:t></a:r></a:p></p:notes>"#;
        zip_with(&d.join("rich.pptx"), &[
            ("ppt/presentation.xml", pres),
            ("ppt/_rels/presentation.xml.rels", pres_rels),
            ("ppt/slides/slide1.xml", s1),
            ("ppt/slides/slide2.xml", s2),
            ("ppt/slides/_rels/slide2.xml.rels", s2_rels),
            ("ppt/notesSlides/notesSlide1.xml", notes1),
        ]);
        let pptx_pages = open(&d.join("rich.pptx")).unwrap();
        assert_eq!(pptx_pages.pages[0], "## 1. First\n\n| K | V |\n| --- | --- |\n| x | 1 |\n\n> Notes: Mention Q4");
        assert_eq!(pptx_pages.pages[1], "## 2. Second");
        let _ = std::fs::remove_dir_all(&d);
    }
}
